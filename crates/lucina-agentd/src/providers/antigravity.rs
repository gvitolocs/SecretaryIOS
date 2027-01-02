//! Antigravity CLI (`agy`) as a first-class provider: the ACP agent `agy acp --stdio` speaks, run
//! under the Google account the owner signed in, and the accounts themselves.
//!
//! [`AntigravityProvider`] is a thin wrapper over [`AcpProvider`]: it builds the launch
//! arguments of a session from the profile directory of the account that is active *now*, read at
//! session start, so a switch takes effect on the next session without a restart. Everything else —
//! the JSON-RPC, the permissions, the model selection, the subagent streaming — is the one
//! [`crate::providers::acp`] already runs and tests, reached through [`AcpProvider::for_command`].
//!
//! **Accounts.** `agy` keeps one profile per `--app-data-dir` under `~/.gemini/`, so a second Google
//! account is a second profile directory (`~/.gemini/antigravity-cli-acct-<8 hex>`) named in
//! `~/.config/lucina-agentd/antigravity-accounts.json` next to the address it is signed in as. A
//! sign-in is `agy acp --app-data-dir <dir> --login`: its Google link is captured, shown to the
//! owner, and the authorization code or callback URL they paste is written to the waiting process's
//! own stdin. `GET /providers/antigravity/accounts` lists them and the
//! `/providers/antigravity/accounts/…` routes ([`crate::api::catalog`]) start, finish, switch and
//! remove one, each owner-only but the listing.
//!
//! **The redaction rule.** Nothing here reads a credential:
//!
//! - a profile's sign-in is the *existence* of `~/.gemini/<dir>/antigravity-oauth-token`, and its
//!   contents are never read, parsed, returned or logged;
//! - the address an account is called is read from the profile's own log (`cli.log`, not a
//!   credential file): the last `applyAuthResult: email=` line of it, and only a value that reads
//!   like an address ([`valid_email`]);
//! - the only text of a sign-in command's output that reaches an answer is an `https://` link whose
//!   host is `accounts.google.com` and whose query carries no credential
//!   ([`extract_google_oauth_url`], [`SECRET_QUERY_KEYS`]). The PKCE authorization request the CLI
//!   prints (`response_type=code`, `code_challenge`, `state`) is what the owner opens, and it holds
//!   no credential, so it is never dropped for carrying one.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use lucina_agents::types::{AgentMode, Capabilities, PersistenceHandle, RuntimeInfo};
use lucina_agents::{PermissionResponse, StreamEvent};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin};
use tokio::sync::mpsc::unbounded_channel;

use crate::process::{kill_tree, resolve_program, start_ticks, Registry};
use crate::provider::{
    EventSink, ModelInfo, Provider, ProviderError, ProviderInfo, Rewind, Session, SessionConfig,
};
use crate::providers::acp::AcpProvider;

pub const ID: &str = "antigravity";
pub const LABEL: &str = "Antigravity CLI";
/// The host's own profile: what `agy` runs when no account is named, and the one account that is
/// never removed from here.
const DEFAULT_ACCOUNT_ID: &str = "default";
/// What the host's own profile is called before its address is known.
const DEFAULT_LABEL: &str = "Default";
/// `agy` takes `--app-data-dir` as a *relative* name — it refuses an absolute one — and keeps the
/// profile under `~/.gemini/<this>/`.
const DEFAULT_APP_DATA_DIR: &str = "antigravity-cli";
/// The prefix of a second account's profile directory.
const ACCOUNT_DIR_PREFIX: &str = "antigravity-cli-acct-";
/// The accounts and the active one, in the owner's config.
const MANIFEST_REL: &str = ".config/lucina-agentd/antigravity-accounts.json";
/// The model a run gets when it names none, and what the picker offers first: Google's model for
/// carrying out a task and for agents side by side.
const DEFAULT_MODEL: &str = "gemini-helium-high";
/// The efforts `agy models` appends to a model's name.
const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh"];
/// The safe mode a run gets when it names none and full-access is off or caller is not the owner.
pub const DEFAULT_MODE_ID: &str = "default";
/// Full-access mode: passes `--dangerously-skip-permissions` to `agy acp` and auto-approves any
/// permission request with its broadest allow option without waiting.
pub const FULL_MODE_ID: &str = "full";
/// The stall time of a session: an Antigravity turn that sends nothing for this long, with no tool
/// call and no permission request open, counts as stalled.
const STALL: Duration = Duration::from_secs(600);

/// Where `agy` keeps its profiles.
const GEMINI_DIR: &str = ".gemini";
/// The file whose existence is a signed-in profile. Its contents are a token: never read.
const TOKEN_FILE: &str = "antigravity-oauth-token";
/// The profile's own log, where it states the account it signed in as. Not a credential file.
const LOG_FILE: &str = "cli.log";
/// The line of that log the signed-in address is read from.
const AUTH_RESULT: &str = "applyAuthResult: email=";
/// The only host a captured sign-in link may belong to.
const GOOGLE_HOST: &str = "accounts.google.com";
/// The labels a profile carries before its account is known, so the address may replace them.
const GENERIC_LABELS: &[&str] = &["default", "google account"];
/// The instructions that go with a sign-in link.
const LOGIN_INSTRUCTIONS: &str = "Open the Google link in your browser, sign in to the Google \
                                 account you want, then paste the authorization code or callback \
                                 URL here.";

/// The most of a profile's log read for the address it signed in as.
const LOG_TAIL: u64 = 64 * 1024;
/// The most of a sign-in command's output kept while the link is looked for.
const OUTPUT_CAP: usize = 64 * 1024;
/// How long a sign-in waits for the Google link.
const LOGIN_CAPTURE: Duration = Duration::from_secs(15);
/// How often the captured output is looked at while waiting.
const POLL: Duration = Duration::from_millis(150);
/// How long the pipes get to flush after the process is gone.
const SETTLE: Duration = Duration::from_millis(50);
/// How long a pasted answer gets to finish the sign-in.
const CODE_WAIT: Duration = Duration::from_secs(30);
/// How long a sign-in is waited for before it is ended.
const PENDING_TTL: Duration = Duration::from_secs(600);
/// At most this many sign-ins are held at once.
const MAX_PENDING: usize = 4;
/// How long a probe run gets to write the account into the profile's log.
const PROBE: Duration = Duration::from_secs(6);
/// How long `agy models` may take to answer.
const MODELS_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a cached model list is used before a provider re-arms the background fetch.
const MODELS_TTL: Duration = Duration::from_secs(300);
/// At most this many models are advertised.
const MODELS_MAX: usize = 64;
/// An advertised model id is at most this many bytes.
const MODEL_ID_MAX_BYTES: usize = 128;
/// A label shown in the picker is at most this many characters.
const MODEL_LABEL_MAX: usize = 128;
/// The longest sign-in link accepted.
const URL_MAX: usize = 2048;
/// The longest answer a paste may be.
const CODE_MAX: usize = 4096;
/// The longest account label kept.
const LABEL_MAX: usize = 96;
/// The longest account id kept.
const ID_MAX: usize = 64;
/// The longest address kept.
const EMAIL_MAX: usize = 128;

/// A query or fragment key naming a credential, so a link that carries one is dropped rather than
/// shown. The PKCE authorization request is not among them: `response_type=code` and
/// `code_challenge` are what the owner opens, and neither is a credential.
const SECRET_QUERY_KEYS: &[&str] = &[
    "access_token",
    "refresh_token",
    "id_token",
    "client_secret",
    "api_key",
    "password",
    "private_key",
    "bearer",
    "jwt",
    "cookie",
    "session",
];

/// What cannot be part of a link at all: anything outside printable ASCII, plus the quotes, brackets
/// and punctuation a terminal prints around one.
const URL_STOP: &str = "\"'`<>()[],;\\|";
/// What a link may end with in a terminal's output, none of it part of the link.
const URL_TRIM: &str = "..,;:!?'\"`)]}";

/// One Google account on this host, as the listing and the picker show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountEntry {
    pub id: String,
    pub label: String,
    /// The address the profile's own log states, when it states one. Never a credential.
    pub email: Option<String>,
    /// The `--app-data-dir` the account runs under: a relative profile name, never a path.
    pub app_data_dir: String,
    /// Whether `~/.gemini/<app_data_dir>/antigravity-oauth-token` is there. Its contents are never
    /// read: existence is the whole answer.
    pub signed_in: bool,
    pub active: bool,
    pub is_default: bool,
    pub added_at: Option<String>,
}

/// Every account on this host, and the one a run gets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountsSnapshot {
    pub provider: String,
    /// Whether `agy` is installed here.
    pub installed: bool,
    pub active_id: Option<String>,
    pub accounts: Vec<AccountEntry>,
}

/// What a sign-in is started for: no account named, a fresh one is allocated; an account named, that
/// one is signed into again under its own profile directory.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartAccountLoginRequest {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
}

/// A sign-in that is waiting for the owner's answer, and the link to open for it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountLoginStart {
    pub login_id: String,
    pub account_id: String,
    pub label: String,
    pub auth_url: String,
    pub instructions: String,
}

/// What a finished sign-in landed on.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountLoginComplete {
    pub account: AccountEntry,
    pub active_id: Option<String>,
    pub accounts: Vec<AccountEntry>,
}

/// Why an account request was refused. Each maps to one status on the routes that answer for them.
#[derive(Debug, Clone, thiserror::Error)]
pub enum AccountError {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    NotFound(String),
    /// The CLI is not here, would not start, or did not answer in time.
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Internal(String),
}

/// Keys written to a session's [`PersistenceHandle::metadata`] and [`RuntimeInfo::extra`] so a
/// resumed session or restarted daemon keeps the exact account it started on.
pub const META_ACCOUNT_ID: &str = "accountId";
pub const META_ACCOUNT_LABEL: &str = "accountLabel";
pub const META_APP_DATA_DIR: &str = "appDataDir";

/// Environment override that keeps `agy` from authenticating via the host desktop keyring
/// (`ChainedAuth: authenticated via keyring`) when running an isolated account profile.
/// `agy` has no CLI flag of its own to disable keyring lookup; pointing the session bus at a
/// nonexistent socket makes it fall back to the profile's own OAuth token file.
pub const KEYRING_BLOCK_ENV: (&str, &str) = ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");

/// Whether `(account_id, app_data_dir)` refers to the host's own default profile (which keeps
/// access to the desktop keyring).
pub fn is_host_profile(account_id: &str, app_data_dir: &str) -> bool {
    account_id == DEFAULT_ACCOUNT_ID || app_data_dir == DEFAULT_APP_DATA_DIR
}

/// Extra environment variables needed to isolate `agy` from the host desktop keyring for a given
/// account profile. Empty for the host's own profile; blocks the session bus for every other
/// profile so `agy` reads that profile's own file instead of the host keyring.
pub fn keyring_env_for(account_id: &str, app_data_dir: &str) -> Vec<(String, String)> {
    if is_host_profile(account_id, app_data_dir) {
        Vec::new()
    } else {
        vec![(
            KEYRING_BLOCK_ENV.0.to_string(),
            KEYRING_BLOCK_ENV.1.to_string(),
        )]
    }
}

/// Compares the email address observed in a profile's `cli.log` after session startup against the
/// chosen account's expected email. If both are known and differ, returns an error reason so the
/// session is ended immediately and never counted against the wrong account.
pub fn verify_session_email(expected: Option<&str>, observed: Option<&str>) -> Result<(), String> {
    let Some(exp) = expected.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let Some(obs) = observed.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    if exp.eq_ignore_ascii_case(obs) {
        return Ok(());
    }
    Err(format!(
        "Antigravity session authenticated as `{obs}` instead of chosen account `{exp}`; \
         ending session to prevent using the wrong account's quota"
    ))
}

/// Default maximum concurrent running sessions per Antigravity account.
pub const DEFAULT_MAX_PER_ACCOUNT: usize = 2;

/// Maximum time an `agy usage --json` query may take (25 seconds).
pub const USAGE_TIMEOUT: Duration = Duration::from_secs(25);
/// Usage older than 1 hour is marked `stale: true`.
pub const USAGE_STALE_SECS: i64 = 3600;
/// Usage poll cadence while an agent is running on an account (15 minutes).
pub const USAGE_POLL_ACTIVE_SECS: i64 = 15 * 60;
/// Usage poll cadence when no agent is running on an account (6 hours).
pub const USAGE_POLL_IDLE_SECS: i64 = 6 * 3600;
/// Remaining fraction below which an account is treated as low-quota and taken last (3%).
pub const LOW_QUOTA_THRESHOLD: f64 = 0.03;

/// Whether `model` is a Gemini model (owner rule: Gemini models only unless `allowNonGemini`).
pub fn is_gemini_model(model: &str) -> bool {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    base.starts_with("gemini")
}

/// The models a run may use, without their effort (owner, 2027-01-02: "use only helium and hydrogen").
/// Neon, Carbon and the orchestrators draw on the same quota and empty it many times faster.
pub const ALLOWED_MODELS: [&str; 2] = ["gemini-helium", "gemini-4-hydrogen"];

/// Whether a run may use `model`, named with or without a provider and an effort.
pub fn may_use_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    base.is_empty() || ALLOWED_MODELS.contains(&model_and_effort(base).0)
}

/// Clock function for deterministic time handling (real daemon uses `Utc::now`; tests inject one).
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(Utc::now)
}

/// Pool settings for spreading sessions across multiple Antigravity accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AntigravityConfig {
    /// Maximum concurrent running sessions per account (`LUCINA_AGENTD_ANTIGRAVITY_MAX_PER_ACCOUNT`,
    /// default 2; 0 disables the per-account cap).
    pub max_per_account: usize,
    /// Keep the host's default profile (`default` / `antigravity-cli`) last when other signed-in,
    /// free accounts exist (`LUCINA_AGENTD_ANTIGRAVITY_KEEP_HOST_PROFILE_FOR_OWNER`, default true).
    pub keep_host_profile_for_owner: bool,
    /// Allow non-Gemini models on `antigravity` (`LUCINA_AGENTD_ANTIGRAVITY_ALLOW_NON_GEMINI`,
    /// default false: owner rule is Gemini models only).
    pub allow_non_gemini: bool,
}

impl Default for AntigravityConfig {
    fn default() -> Self {
        Self {
            max_per_account: DEFAULT_MAX_PER_ACCOUNT,
            keep_host_profile_for_owner: true,
            allow_non_gemini: false,
        }
    }
}

impl AntigravityConfig {
    pub fn from_env() -> Self {
        let d = Self::default();
        let max_per_account = std::env::var("LUCINA_AGENTD_ANTIGRAVITY_MAX_PER_ACCOUNT")
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(d.max_per_account);
        let keep_host_profile_for_owner =
            std::env::var("LUCINA_AGENTD_ANTIGRAVITY_KEEP_HOST_PROFILE_FOR_OWNER")
                .ok()
                .map(|s| {
                    let v = s.trim().to_ascii_lowercase();
                    !matches!(v.as_str(), "0" | "false" | "no" | "off")
                })
                .unwrap_or(d.keep_host_profile_for_owner);
        let allow_non_gemini = std::env::var("LUCINA_AGENTD_ANTIGRAVITY_ALLOW_NON_GEMINI")
            .ok()
            .map(|s| {
                let v = s.trim().to_ascii_lowercase();
                matches!(v.as_str(), "1" | "true" | "yes" | "on")
            })
            .unwrap_or(d.allow_non_gemini);
        Self {
            max_per_account,
            keep_host_profile_for_owner,
            allow_non_gemini,
        }
    }
}

/// One quota bucket returned by `agy usage --json` (e.g. `gemini-weekly`, `gemini-5h`,
/// `3p-weekly`, `3p-5h`, or any future bucket id).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageBucket {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    pub remaining_fraction: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_time: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One model-family group returned by `agy usage --json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageGroup {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub buckets: Vec<UsageBucket>,
}

/// Last good `agy usage --json` answer cached/persisted for an account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredUsage {
    pub checked_at: String,
    #[serde(default)]
    pub groups: Vec<UsageGroup>,
}

/// Usage payload reported by `GET /providers/antigravity/accounts`, with `stale` evaluated
/// against the current clock (> 1 hour old).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageView {
    pub checked_at: String,
    pub stale: bool,
    #[serde(default)]
    pub groups: Vec<UsageGroup>,
}

impl UsageView {
    pub fn from_stored(stored: &StoredUsage, now: DateTime<Utc>) -> Self {
        let stale = parse_rfc3339(Some(&stored.checked_at)).is_none_or(|t| {
            now.signed_duration_since(t) > chrono::Duration::seconds(USAGE_STALE_SECS)
        });
        Self {
            checked_at: stored.checked_at.clone(),
            stale,
            groups: stored.groups.clone(),
        }
    }
}

/// One running agent currently bound to an Antigravity account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningAgentRef {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Live running count and agent references for an account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningView {
    pub count: usize,
    #[serde(default)]
    pub agents: Vec<RunningAgentRef>,
}

/// Active quota hold on an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldInfo {
    pub until: String,
    pub reason: String,
}

/// One model offered by an Antigravity account (`id`, `name`, and thinking levels).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountModelView {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub thinking_levels: Vec<String>,
}

/// Aggregate availability summary beside the accounts list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountsSummary {
    pub total: usize,
    pub signed_in: usize,
    pub free_now: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earliest_renewal: Option<String>,
}

/// One Google account on this host, enriched with live runtime, models, usage, and hold state
/// for `GET /providers/antigravity/accounts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    #[serde(flatten)]
    pub entry: AccountEntry,
    #[serde(default)]
    pub preferred: bool,
    #[serde(default)]
    pub is_host_profile: bool,
    #[serde(default)]
    pub running: RunningView,
    #[serde(default)]
    pub runs_this_week: usize,
    #[serde(default)]
    pub held: Option<HeldInfo>,
    #[serde(default)]
    pub exhausted_until: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub last_used: Option<String>,
    #[serde(default)]
    pub models: Vec<AccountModelView>,
    #[serde(default)]
    pub usage: Option<UsageView>,
}

/// Every account on this host with live runtime, usage, and summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountsView {
    pub provider: String,
    pub installed: bool,
    pub active_id: Option<String>,
    pub summary: AccountsSummary,
    pub accounts: Vec<AccountView>,
}

/// One account stored in `antigravity-accounts.json`. Backward-compatible with older manifests
/// that contain only the fields of [`AccountEntry`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAccount {
    #[serde(flatten)]
    entry: AccountEntry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exhausted_until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_used: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    run_timestamps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    usage: Option<StoredUsage>,
}

/// Full manifest format on disk (`~/.config/lucina-agentd/antigravity-accounts.json`), keeping
/// quota holds, last-used timestamps, cached usage, and optional pool settings alongside the
/// account list.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountManifest {
    #[serde(default)]
    active_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_per_account: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep_host_profile_for_owner: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    allow_non_gemini: Option<bool>,
    #[serde(default)]
    accounts: Vec<StoredAccount>,
}

/// The accounts the manifest lists, and which one is active. A file that is missing, unreadable or
/// unparsable says nothing: the profiles on disk are still discovered, and nothing is overwritten
/// until a sign-in, a switch or a removal writes it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    #[serde(default)]
    active_id: Option<String>,
    #[serde(default)]
    accounts: Vec<AccountEntry>,
}

/// Serializes manifest read-modify-writes inside this process so concurrent sessions updating
/// `lastUsed` or `exhaustedUntil` never race on the manifest or its temp file.
static MANIFEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn lock_manifest() -> std::sync::MutexGuard<'static, ()> {
    MANIFEST_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// A sign-in waiting for the owner's answer: its process, the pipe its answer goes to, and the
/// profile it signs into.
struct PendingLogin {
    account_id: String,
    label: String,
    app_data_dir: String,
    stdin: ChildStdin,
    child: Child,
    pid: u32,
    ticks: Option<u64>,
    created_at: Instant,
}

/// The sign-ins waiting for an answer, by login id. A daemon that ends leaves them to
/// [`prune_pending`] and to the process group each one owns.
static PENDING_LOGINS: OnceLock<Mutex<HashMap<String, PendingLogin>>> = OnceLock::new();

fn pending() -> &'static Mutex<HashMap<String, PendingLogin>> {
    PENDING_LOGINS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_pending() -> std::sync::MutexGuard<'static, HashMap<String, PendingLogin>> {
    pending().lock().unwrap_or_else(|p| p.into_inner())
}

/// The live Antigravity providers, so a sign-in or a switch can renew what they advertise: the model
/// list belongs to the account that is signed in. Weak, so a provider that is gone is never kept
/// alive by this.
static PROVIDERS: OnceLock<Mutex<Vec<Weak<AntigravityProvider>>>> = OnceLock::new();

fn providers() -> &'static Mutex<Vec<Weak<AntigravityProvider>>> {
    PROVIDERS.get_or_init(|| Mutex::new(Vec::new()))
}

fn register(provider: &Arc<AntigravityProvider>) {
    let mut guard = providers().lock().unwrap_or_else(|p| p.into_inner());
    guard.retain(|w| w.strong_count() > 0);
    guard.push(Arc::downgrade(provider));
}

/// Renews the model list of every live provider: a sign-in or a switch changes the account the CLI
/// runs as, and with it the models it answers with. Nothing is registered in a plain unit test, so
/// this is a no-op there.
fn refresh_registered_models() {
    let live: Vec<Arc<AntigravityProvider>> = {
        let guard = providers().lock().unwrap_or_else(|p| p.into_inner());
        guard.iter().filter_map(Weak::upgrade).collect()
    };
    for provider in live {
        kick_models(&provider.models, provider.bin.clone());
    }
}

/// What `agy models` answered last, and when: a failed fetch keeps the last good list, and `info()`
/// never waits for one.
#[derive(Default)]
struct ModelCacheState {
    /// When the list was last fetched or tried, whatever came of it.
    tried_at: Option<Instant>,
    models: Vec<ModelInfo>,
    fetching: bool,
}

fn lock_models(models: &Mutex<ModelCacheState>) -> std::sync::MutexGuard<'_, ModelCacheState> {
    models.lock().unwrap_or_else(|p| p.into_inner())
}

/// Clears the cache's `fetching` flag when the fetch task is done with, however it got there: a task
/// that dies before it records an outcome cannot otherwise leave the list unfetched for the life of
/// the process.
struct FetchGuard {
    models: Arc<Mutex<ModelCacheState>>,
}

impl Drop for FetchGuard {
    fn drop(&mut self) {
        lock_models(&self.models).fetching = false;
    }
}

/// Starts a background `agy models` fetch when the cached list is empty or older than
/// [`MODELS_TTL`] and none is running. Returns at once: [`AntigravityProvider::info`] calls it, so a
/// stale list is renewed by the asking itself.
fn kick_models(models: &Arc<Mutex<ModelCacheState>>, bin: PathBuf) {
    {
        let mut st = lock_models(models);
        if st.fetching || st.tried_at.is_some_and(|t| t.elapsed() < MODELS_TTL) {
            return;
        }
        // With no runtime around (the CLI, a plain unit test) nothing can run in the background.
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        st.fetching = true;
    }
    let models = Arc::clone(models);
    tokio::spawn(async move {
        // Whatever ends the task — its answer, a panic, a runtime taking it away — the fetch is over
        // with, and the next ask can start a new one.
        let _finished = FetchGuard {
            models: models.clone(),
        };
        let fetched = fetch_models(&bin).await;
        let mut st = lock_models(&models);
        st.tried_at = Some(Instant::now());
        if let Some(list) = fetched {
            st.models = list;
        }
    });
}

/// Creates a temporary shim `HOME` whose `.gemini/antigravity-cli` is a symlink to
/// `home/.gemini/<app_data_dir>`, for `agy` subcommands that lack `--app-data-dir`
/// (`agy usage --json`, `agy models`). For the host's own profile, returns `home` directly.
/// Never reads or copies any login file, and never touches `/tmp`.
fn profile_shim_home(
    home: &Path,
    account_id: &str,
    app_data_dir: &str,
) -> std::io::Result<(PathBuf, Option<tempfile::TempDir>)> {
    if is_host_profile(account_id, app_data_dir) {
        return Ok((home.to_path_buf(), None));
    }
    let shim_root = home.join(".cache/lucina-agentd/agy-shim");
    std::fs::create_dir_all(&shim_root)?;
    let td = tempfile::tempdir_in(&shim_root)?;
    let gemini_dir = td.path().join(GEMINI_DIR);
    std::fs::create_dir_all(&gemini_dir)?;
    let target = home.join(GEMINI_DIR).join(app_data_dir);
    let link = gemini_dir.join(DEFAULT_APP_DATA_DIR);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link)?;
    Ok((td.path().to_path_buf(), Some(td)))
}

/// Parses `agy usage --json` output (`command.data.groups[]` with `buckets[]`).
/// Preserves every group and every bucket (including missing `reset_time`, `disabled`,
/// `3p-*`, and any new bucket id). Returns `None` on invalid or empty JSON.
pub fn parse_agy_usage_json(raw: &str, checked_at: DateTime<Utc>) -> Option<StoredUsage> {
    let v: Value = serde_json::from_str(raw.trim()).ok()?;
    let groups_val = v
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .or_else(|| v.get("data").and_then(|d| d.get("groups")))
        .or_else(|| v.get("groups"))
        .and_then(Value::as_array)?;
    let mut groups = Vec::with_capacity(groups_val.len());
    for g in groups_val {
        let name = g
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown")
            .to_string();
        let description = g
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut buckets = Vec::new();
        for b in g
            .get("buckets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(id) = b
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let window = b
                .get("window")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let disabled = b.get("disabled").and_then(Value::as_bool).unwrap_or(false);
            let remaining_fraction = b
                .get("remaining_fraction")
                .or_else(|| b.get("remainingFraction"))
                .and_then(Value::as_f64)
                .map(|f| f.clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let reset_time = b
                .get("reset_time")
                .or_else(|| b.get("resetTime"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|raw_ts| {
                    parse_rfc3339(Some(raw_ts))
                        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                });
            let b_desc = b
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            buckets.push(UsageBucket {
                id: id.to_string(),
                window,
                remaining_fraction,
                reset_time,
                disabled,
                description: b_desc,
            });
        }
        groups.push(UsageGroup {
            name,
            description,
            buckets,
        });
    }
    Some(StoredUsage {
        checked_at: checked_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        groups,
    })
}

/// Runs `agy usage --json` for one account profile using a symlinked shim `HOME` (so no token
/// file is read or copied) and blocking the host keyring for non-host profiles. Capped at
/// [`USAGE_TIMEOUT`] (25 s).
pub async fn fetch_usage_for_account(
    home: &Path,
    bin: &Path,
    account_id: &str,
    app_data_dir: &str,
    checked_at: DateTime<Utc>,
) -> Option<StoredUsage> {
    let (run_home, _shim_guard) = profile_shim_home(home, account_id, app_data_dir).ok()?;
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(["usage", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_clear()
        .envs(crate::env::scrubbed_env(&[]))
        .env("HOME", &run_home)
        .envs(keyring_env_for(account_id, app_data_dir));
    let ran = tokio::time::timeout(USAGE_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !ran.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&ran.stdout);
    parse_agy_usage_json(&text, checked_at)
}

/// Thinking levels recognized from `agy models` ids or an optional 3rd tab column.
const AGY_THINKING_LEVELS: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];

/// Parses `agy models` output into [`AccountModelView`] entries with id, name, and thinking levels.
pub fn parse_account_models(stdout: &str) -> Vec<AccountModelView> {
    let mut out = Vec::new();
    for raw in stdout.lines() {
        if out.len() >= MODELS_MAX {
            break;
        }
        let line = raw.trim_end();
        if line.is_empty() || line.starts_with("Fetching") {
            continue;
        }
        let mut parts = line.split('\t');
        let Some(id) = parts.next().map(str::trim) else {
            continue;
        };
        let Some(name_raw) = parts.next().map(str::trim) else {
            continue;
        };
        if !model_id_ok(id) || out.iter().any(|m: &AccountModelView| m.id == id) {
            continue;
        }
        let shown: String = name_raw
            .chars()
            .filter(|c| !c.is_control())
            .take(MODEL_LABEL_MAX)
            .collect();
        let name = if shown.is_empty() {
            id.to_string()
        } else {
            shown
        };
        let thinking_levels = if let Some(col3) = parts.next() {
            col3.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        } else {
            let lower = id.to_ascii_lowercase();
            AGY_THINKING_LEVELS
                .iter()
                .find(|lvl| lower.ends_with(&format!("-{lvl}")))
                .map(|lvl| vec![(*lvl).to_string()])
                .unwrap_or_default()
        };
        out.push(AccountModelView {
            id: id.to_string(),
            name,
            thinking_levels,
        });
    }
    out
}

/// Runs `agy models` for one account profile using a symlinked shim `HOME` and blocking the host
/// keyring for non-host profiles.
pub async fn fetch_models_for_account(
    home: &Path,
    bin: &Path,
    account_id: &str,
    app_data_dir: &str,
) -> Option<Vec<AccountModelView>> {
    let (run_home, _shim_guard) = profile_shim_home(home, account_id, app_data_dir).ok()?;
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("models")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_clear()
        .envs(crate::env::scrubbed_env(&[]))
        .env("HOME", &run_home)
        .envs(keyring_env_for(account_id, app_data_dir));
    let ran = tokio::time::timeout(MODELS_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !ran.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&ran.stdout);
    let models = parse_account_models(&text);
    (!models.is_empty()).then_some(models)
}

/// The models `agy` answers with, or `None` when the CLI is not there, does not answer in time, or
/// says nothing that can be read. Nothing of its output is kept beyond the parsed list.
async fn fetch_models(bin: &Path) -> Option<Vec<ModelInfo>> {
    let home = home_dir();
    let active_dir = active_app_data_dir_at(&home);
    let active_id = if active_dir == DEFAULT_APP_DATA_DIR {
        DEFAULT_ACCOUNT_ID
    } else {
        active_dir.as_str()
    };
    let (run_home, _shim_guard) =
        profile_shim_home(&home, active_id, &active_dir).unwrap_or_else(|_| (home.clone(), None));
    let ran = tokio::time::timeout(MODELS_TIMEOUT, async {
        tokio::process::Command::new(bin)
            .arg("models")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear()
            .envs(crate::env::scrubbed_env(&[]))
            .env("HOME", &run_home)
            .envs(keyring_env_for(active_id, &active_dir))
            .output()
            .await
    })
    .await
    .ok()?
    .ok()?;
    if !ran.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&ran.stdout).into_owned();
    let models = parse_agy_models_output(&text);
    (!models.is_empty()).then_some(models)
}

/// What the picker is offered: the CLI's list, with [`DEFAULT_MODEL`] first and the only default, so
/// what a run asks for is what the picker says it gets.
#[cfg_attr(not(test), allow(dead_code))]
fn advertised(models: &Arc<Mutex<ModelCacheState>>) -> Vec<ModelInfo> {
    advertised_with(models, false)
}

fn advertised_with(models: &Arc<Mutex<ModelCacheState>>, allow_non_gemini: bool) -> Vec<ModelInfo> {
    let cached = lock_models(models).models.clone();
    let mut out: Vec<ModelInfo> = cached
        .iter()
        .filter_map(|m| {
            let id = m.id.trim();
            model_id_ok(id).then(|| ModelInfo {
                id: id.to_string(),
                label: m.label.clone(),
                description: m.description.clone(),
                is_default: id == DEFAULT_MODEL,
                is_selectable: allow_non_gemini || may_use_model(id),
                default_thinking_option_id: None,
            })
        })
        .collect();
    if !out.iter().any(|m| m.id == DEFAULT_MODEL) {
        out.insert(
            0,
            ModelInfo {
                id: DEFAULT_MODEL.into(),
                label: DEFAULT_MODEL.into(),
                description: None,
                is_default: true,
                is_selectable: true,
                default_thinking_option_id: None,
            },
        );
    }
    for m in &mut out {
        m.is_default = m.id == DEFAULT_MODEL;
    }
    out.truncate(MODELS_MAX);
    out
}

/// A listed id as the agent takes it: `agy models` lists one line per effort (`gemini-helium-high`),
/// but a session is given the model (`gemini-helium`) and the effort apart, and refuses the joined id.
fn model_and_effort(id: &str) -> (&str, Option<&str>) {
    match id.rsplit_once('-') {
        Some((model, effort)) if EFFORTS.contains(&effort) => (model, Some(effort)),
        _ => (id, None),
    }
}

/// The run as the agent takes it. An effort the run names itself wins over the one in the id.
fn for_agent(mut config: SessionConfig) -> SessionConfig {
    let wanted = config
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let (model, effort) = model_and_effort(wanted.unwrap_or(DEFAULT_MODEL));
    let (model, effort) = (model.to_string(), effort.map(str::to_string));
    config.model = Some(model);
    config.thinking_option_id = config.thinking_option_id.or(effort);
    config
}

/// An id `agy models` reports that can be advertised and handed to the agent as data: non-empty,
/// bounded, and letters, digits and `. : _ - /`.
fn model_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MODEL_ID_MAX_BYTES
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | ':' | '_' | '-' | '/'))
}

/// The models `agy models` lists, one per line as `<id><TAB><label>`: a line without a tab, an empty
/// line and the CLI's own `Fetching …` notice are not models. [`DEFAULT_MODEL`] is the default; when
/// the CLI does not list it, the first model it does list stands in.
fn parse_agy_models_output(stdout: &str) -> Vec<ModelInfo> {
    let mut out: Vec<ModelInfo> = Vec::new();
    for raw in stdout.lines() {
        if out.len() >= MODELS_MAX {
            break;
        }
        let line = raw.trim_end();
        if line.is_empty() || line.starts_with("Fetching") {
            continue;
        }
        let Some((id, label)) = line.split_once('\t') else {
            continue;
        };
        let id = id.trim();
        if !model_id_ok(id) || out.iter().any(|m| m.id == id) {
            continue;
        }
        let label = label.trim();
        let shown: String = label
            .chars()
            .filter(|c| !c.is_control())
            .take(MODEL_LABEL_MAX)
            .collect();
        out.push(ModelInfo {
            id: id.to_string(),
            label: if shown.is_empty() {
                id.to_string()
            } else {
                shown
            },
            description: None,
            is_default: id == DEFAULT_MODEL,
            is_selectable: true,
            default_thinking_option_id: None,
        });
    }
    if !out.is_empty() && !out.iter().any(|m| m.is_default) {
        out[0].is_default = true;
    }
    out
}

/// The Antigravity CLI, when it is installed.
pub fn find_bin() -> Option<PathBuf> {
    resolve_program("agy").or_else(|| resolve_program("~/.local/bin/agy"))
}

fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
}

/// Where a profile's sign-in lives. Only its existence is ever asked: its contents are a token, and
/// nothing here reads, parses, returns or logs them.
fn token_path(home: &Path, app_data_dir: &str) -> PathBuf {
    home.join(GEMINI_DIR).join(app_data_dir).join(TOKEN_FILE)
}

/// The profile directory of a run: the active account's, or the host's own when no account is. Read
/// at session start, so a switch takes effect on the next session.
pub fn active_app_data_dir() -> String {
    active_app_data_dir_at(&home_dir())
}

/// [`active_app_data_dir`] for a given home.
pub fn active_app_data_dir_at(home: &Path) -> String {
    let Ok(snapshot) = list_accounts_at(home, true) else {
        return DEFAULT_APP_DATA_DIR.into();
    };
    let active = snapshot.active_id.as_deref();
    snapshot
        .accounts
        .iter()
        .find(|e| Some(e.id.as_str()) == active)
        .map(|e| e.app_data_dir.as_str())
        .filter(|dir| valid_app_data_dir(dir))
        .unwrap_or(DEFAULT_APP_DATA_DIR)
        .to_string()
}

/// Every account on this host.
pub fn list_accounts() -> Result<AccountsSnapshot, AccountError> {
    list_accounts_at(&home_dir(), find_bin().is_some())
}

/// [`list_accounts`] from a home directory and an installed flag, so a test never reads the real
/// `HOME` or `PATH`.
pub fn list_accounts_at(home: &Path, has_bin: bool) -> Result<AccountsSnapshot, AccountError> {
    if home.as_os_str().is_empty() {
        return Err(AccountError::Internal(
            "HOME is not set: no Antigravity profile can be found".into(),
        ));
    }
    let (manifest_active, mut accounts) = discover(home);
    let active_id = manifest_active
        .filter(|id| accounts.iter().any(|e| &e.id == id))
        .or_else(|| accounts.iter().find(|e| e.signed_in).map(|e| e.id.clone()))
        .unwrap_or_else(|| DEFAULT_ACCOUNT_ID.to_string());
    for entry in &mut accounts {
        entry.active = entry.id == active_id;
    }
    Ok(AccountsSnapshot {
        provider: ID.into(),
        installed: has_bin,
        active_id: Some(active_id),
        accounts,
    })
}

fn discover_stored(home: &Path) -> (AccountManifest, Vec<StoredAccount>) {
    let manifest = load_account_manifest(home);
    let mut accounts: Vec<StoredAccount> = manifest
        .accounts
        .iter()
        .filter(|a| keep(&a.entry))
        .cloned()
        .collect();
    if !accounts.iter().any(|a| a.entry.id == DEFAULT_ACCOUNT_ID)
        && token_path(home, DEFAULT_APP_DATA_DIR).exists()
    {
        accounts.insert(
            0,
            StoredAccount {
                entry: AccountEntry {
                    id: DEFAULT_ACCOUNT_ID.into(),
                    label: DEFAULT_LABEL.into(),
                    email: None,
                    app_data_dir: DEFAULT_APP_DATA_DIR.into(),
                    signed_in: true,
                    active: false,
                    is_default: true,
                    added_at: None,
                },
                exhausted_until: None,
                reason: None,
                last_used: None,
                run_timestamps: Vec::new(),
                usage: None,
            },
        );
    }
    for acc in &mut accounts {
        let entry = &mut acc.entry;
        entry.signed_in = token_path(home, &entry.app_data_dir).exists();
        if entry.email.is_none() && entry.signed_in {
            if let Some(email) = discover_email(home, &entry.app_data_dir) {
                entry.email = Some(email.clone());
                if is_generic_label(&entry.label) {
                    entry.label = email;
                }
            }
        }
        entry.is_default = entry.id == DEFAULT_ACCOUNT_ID;
    }
    (manifest, accounts)
}

/// The accounts of the manifest that are safe to keep, plus the host's own profile when its sign-in
/// is there and the manifest does not list it. Each one's `signed_in`, address and label are read
/// off the disk; `active` is resolved by the caller.
fn discover(home: &Path) -> (Option<String>, Vec<AccountEntry>) {
    let (manifest, stored) = discover_stored(home);
    (
        manifest.active_id,
        stored.into_iter().map(|s| s.entry).collect(),
    )
}

/// Whether one manifest entry is safe to keep: an id that is not a path, and an `app_data_dir` that
/// is a relative profile name `agy` accepts.
fn keep(entry: &AccountEntry) -> bool {
    safe_id(&entry.id) && valid_app_data_dir(&entry.app_data_dir)
}

fn load_account_manifest(home: &Path) -> AccountManifest {
    let path = manifest_path(home);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return AccountManifest::default();
    };
    match serde_json::from_str::<AccountManifest>(&text) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "unreadable Antigravity account manifest: the profiles on disk are still listed"
            );
            AccountManifest::default()
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn load_manifest(home: &Path) -> Manifest {
    let path = manifest_path(home);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Manifest::default();
    };
    match serde_json::from_str::<Manifest>(&text) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "unreadable Antigravity account manifest: the profiles on disk are still listed"
            );
            Manifest::default()
        }
    }
}

fn manifest_path(home: &Path) -> PathBuf {
    home.join(MANIFEST_REL)
}

/// Writes the manifest, atomically and only to the owner: a half-written file would lose the list of
/// accounts, and one the group could read would not be the daemon's to leave about.
fn save_account_manifest(home: &Path, manifest: &AccountManifest) -> Result<(), AccountError> {
    let path = manifest_path(home);
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .ok_or_else(|| AccountError::Internal("no directory for the account manifest".into()))?;
    // Unique temporary per write in the same directory, renamed over the manifest: a reader sees
    // either the old file or the new one, never a half-written one, and concurrent writes never
    // collide on the temp path.
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        "antigravity-accounts.json.{}.{}.tmp",
        std::process::id(),
        seq
    ));
    let body = serde_json::to_string_pretty(manifest)
        .map_err(|e| AccountError::Internal(format!("cannot write the account manifest: {e}")))?;
    std::fs::create_dir_all(dir)
        .map_err(|e| AccountError::Internal(format!("cannot create {}: {e}", dir.display())))?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| AccountError::Internal(format!("cannot write {}: {e}", tmp.display())))?;
    file.write_all(body.as_bytes())
        .map_err(|e| AccountError::Internal(format!("cannot write {}: {e}", tmp.display())))?;
    file.flush()
        .map_err(|e| AccountError::Internal(format!("cannot write {}: {e}", tmp.display())))?;
    drop(file);
    #[cfg(unix)]
    {
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).map_err(|e| {
            AccountError::Internal(format!("cannot set permissions on {}: {e}", tmp.display()))
        })?;
    }
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        AccountError::Internal(format!("cannot install {}: {e}", path.display()))
    })?;
    Ok(())
}

/// The address a profile signed in as, out of its own log.
fn discover_email(home: &Path, app_data_dir: &str) -> Option<String> {
    let log = home.join(GEMINI_DIR).join(app_data_dir).join(LOG_FILE);
    extract_email_from_log(&log_tail(&log)?)
}

/// Current byte length of the profile's `cli.log` (0 when missing), used to read only what a
/// newly started session wrote.
fn log_len(home: &Path, app_data_dir: &str) -> u64 {
    let log = home.join(GEMINI_DIR).join(app_data_dir).join(LOG_FILE);
    std::fs::metadata(log).map(|m| m.len()).unwrap_or(0)
}

/// Reads the last `applyAuthResult: email=` written to the profile's `cli.log` at or after
/// `offset` (falling back to the tail from 0 if the file was recreated/truncated or `offset == 0`).
fn read_email_since(home: &Path, app_data_dir: &str, offset: u64) -> Option<String> {
    let log = home.join(GEMINI_DIR).join(app_data_dir).join(LOG_FILE);
    let meta = std::fs::metadata(&log).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let start = if meta.len() < offset {
        0
    } else if offset == 0 {
        meta.len().saturating_sub(LOG_TAIL)
    } else {
        offset.max(meta.len().saturating_sub(LOG_TAIL))
    };
    if start >= meta.len() {
        return None;
    }
    let mut file = std::fs::File::open(&log).ok()?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(LOG_TAIL)
        .read_to_end(&mut buf)
        .ok()?;
    extract_email_from_log(&String::from_utf8_lossy(&buf))
}

/// The last [`LOG_TAIL`] bytes of a file: the account is stated near the end, and the log only ever
/// grows.
fn log_tail(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let from = meta.len().saturating_sub(LOG_TAIL);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(LOG_TAIL)
        .read_to_end(&mut buf)
        .ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// The account a profile signed in as: the last `applyAuthResult: email=` line of its log that holds
/// an address ([`valid_email`]). The log is not a credential file, and only the address is taken.
fn extract_email_from_log(text: &str) -> Option<String> {
    text.lines().rev().filter_map(email_of_line).next()
}

fn email_of_line(line: &str) -> Option<String> {
    let rest = line.split_once(AUTH_RESULT)?.1;
    let email = rest
        .split([',', ' ', '\t', '"', '\'', '}', ']', ')', ';'])
        .next()
        .unwrap_or_default()
        .trim();
    valid_email(email).then(|| email.to_string())
}

/// Whether a value reads like an address rather than a credential or a key: bounded, holding exactly
/// the shape of one, and nothing but printable ASCII — so no whitespace and no control character is
/// ever carried back.
fn valid_email(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= EMAIL_MAX
        && value.contains('@')
        && value.chars().all(|c| c.is_ascii_graphic())
}

fn is_generic_label(label: &str) -> bool {
    GENERIC_LABELS.contains(&label.trim().to_ascii_lowercase().as_str())
}

/// Whether `agy` would take `name` as a profile directory: a relative name, either the host's own or
/// `antigravity-cli-acct-` followed by 1 to 32 lowercase letters, digits and dashes
/// (`^antigravity-cli-acct-[a-z0-9][a-z0-9-]{0,31}$`). An absolute path, a `/`, a `..` or anything
/// else is refused: the name goes on a command line and names a directory under `~/.gemini/`.
fn valid_app_data_dir(name: &str) -> bool {
    name == DEFAULT_APP_DATA_DIR || is_account_profile(name)
}

fn is_account_profile(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(ACCOUNT_DIR_PREFIX) else {
        return false;
    };
    let mut chars = rest.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    rest.len() <= 32 && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Whether `id` names an account without being a path: bounded, and letters, digits, `-` and `_` — so
/// no `/`, no `.` and no `..` can come back as one.
fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= ID_MAX
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The label an account is called: what the owner asked for, cleaned and capped, or `fallback`.
fn label_of(asked: Option<&str>, fallback: &str) -> String {
    let cleaned: String = asked
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(LABEL_MAX)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Every `https://` link in `text`, in the order they appear, each cut at the first character that
/// cannot be part of a link and trimmed of the punctuation a terminal prints after one.
fn urls(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = text[from..].find("https://") {
        let start = from + rel;
        let end = text[start..]
            .find(|c: char| !is_url_char(c))
            .map_or(text.len(), |n| start + n);
        from = end;
        let cut = trim_url(&text[start..end]);
        if !cut.is_empty() {
            out.push(cut.to_string());
        }
    }
    out
}

fn is_url_char(c: char) -> bool {
    ('!'..='~').contains(&c) && !URL_STOP.contains(c)
}

fn trim_url(raw: &str) -> &str {
    let keep = raw
        .char_indices()
        .rfind(|(_, c)| !URL_TRIM.contains(*c))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or_default();
    &raw[..keep]
}

/// The Google sign-in link out of a sign-in command's output, and nothing else of it: the output can
/// hold a credential, so only an `https://` link whose host is `accounts.google.com`, whose length is
/// bounded and whose query carries no credential, is ever returned.
fn extract_google_oauth_url(text: &str) -> Option<String> {
    urls(text).into_iter().find(|url| google_sign_in(url))
}

fn google_sign_in(url: &str) -> bool {
    if url.len() > URL_MAX {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    // A `user@` in front of the host is not Google's, and neither is a host that merely starts with
    // Google's.
    if authority.contains('@') {
        return false;
    }
    let host = authority.split(':').next().unwrap_or(authority);
    host.eq_ignore_ascii_case(GOOGLE_HOST) && !carries_secret(url)
}

/// Whether a link's query or fragment carries a credential under one of [`SECRET_QUERY_KEYS`].
fn carries_secret(url: &str) -> bool {
    let from = url.find(['?', '#']).unwrap_or(url.len());
    url[from..]
        .split(['?', '&', '#'])
        .filter_map(|kv| kv.split_once('='))
        .any(|(k, _)| SECRET_QUERY_KEYS.contains(&k.to_ascii_lowercase().as_str()))
}

/// Ends the sign-ins that waited longer than [`PENDING_TTL`]. Each one owns a process group, so the
/// whole of it is signalled, by its number and its start time: a pid that was reused is never
/// signalled through.
fn prune_pending() {
    let stale: Vec<String> = {
        let guard = lock_pending();
        let now = Instant::now();
        guard
            .iter()
            .filter(|(_, p)| now.duration_since(p.created_at) >= PENDING_TTL)
            .map(|(id, _)| id.clone())
            .collect()
    };
    for id in stale {
        if let Some(gone) = lock_pending().remove(&id) {
            if let Some(ticks) = gone.ticks {
                kill_tree(gone.pid, ticks);
            }
            let mut child = gone.child;
            if tokio::runtime::Handle::try_current().is_ok() {
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                });
            }
        }
    }
}

/// What a sign-in is started for, and the profile directory it runs under: an account named is signed
/// into again under its own directory, and an account unnamed gets a fresh one.
fn plan_account(
    home: &Path,
    req: StartAccountLoginRequest,
) -> Result<(String, String, String), AccountError> {
    let asked_label = req.label.as_deref();
    let asked_id = req
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty());
    if let Some(id) = asked_id {
        if id == DEFAULT_ACCOUNT_ID {
            let label = label_of(asked_label, DEFAULT_LABEL);
            return Ok((
                DEFAULT_ACCOUNT_ID.into(),
                label,
                DEFAULT_APP_DATA_DIR.into(),
            ));
        }
        let manifest = load_manifest(home);
        let entry = manifest
            .accounts
            .iter()
            .find(|e| e.id == id && keep(e))
            .ok_or_else(|| AccountError::NotFound(format!("no Antigravity account `{id}`")))?;
        let label = label_of(asked_label, &entry.label);
        return Ok((entry.id.clone(), label, entry.app_data_dir.clone()));
    }
    // A fresh profile per new account. `agy` refuses an absolute `--app-data-dir`, so the name is
    // relative and shaped like `[a-z0-9][a-z0-9-]{0,31}`.
    let full = uuid::Uuid::new_v4().simple().to_string();
    let short = &full[..8];
    let account_id = format!("acct-{short}");
    let app_data_dir = format!("{ACCOUNT_DIR_PREFIX}{short}");
    let fallback = format!("Google account ({short})");
    let label = label_of(asked_label, &fallback);
    Ok((account_id, label, app_data_dir))
}

/// Starts a sign-in for one Google account and answers with the link to open. The process outlives
/// the answer on purpose: it waits for the owner's code on its own stdin, and its group is its own,
/// so [`prune_pending`] can end the whole of it.
pub async fn start_account_login(
    req: StartAccountLoginRequest,
) -> Result<AccountLoginStart, AccountError> {
    prune_pending();
    let home = home_dir();
    if home.as_os_str().is_empty() {
        return Err(AccountError::Internal(
            "HOME is not set: no Antigravity profile can be signed into".into(),
        ));
    }
    let Some(bin) = find_bin() else {
        return Err(AccountError::Unavailable(
            "the Antigravity CLI (`agy`) is not installed on this host".into(),
        ));
    };
    let (account_id, label, app_data_dir) = plan_account(&home, req)?;
    {
        let guard = lock_pending();
        if guard.len() >= MAX_PENDING {
            return Err(AccountError::Unavailable(format!(
                "{MAX_PENDING} Antigravity sign-ins are already waiting for an answer; finish one \
                 before starting another"
            )));
        }
    }
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(["acp", "--app-data-dir", &app_data_dir, "--login"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .envs(crate::env::scrubbed_env(&[]))
        .envs(keyring_env_for(&account_id, &app_data_dir))
        .env("BROWSER", "/bin/false")
        .env("DISPLAY", "")
        .process_group(0);
    let mut child = cmd.spawn().map_err(|e| {
        AccountError::Unavailable(format!(
            "cannot start `agy acp --app-data-dir {app_data_dir} --login`: {e}"
        ))
    })?;
    let pid = child.id().unwrap_or_default();
    let ticks = start_ticks(pid);
    let Some(stdin) = child.stdin.take() else {
        if let Some(t) = ticks {
            kill_tree(pid, t);
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
        return Err(AccountError::Unavailable(
            "the Antigravity sign-in process has no input pipe".into(),
        ));
    };
    let seen = Arc::new(Mutex::new(String::new()));
    if let Some(out) = child.stdout.take() {
        copy_output(out, seen.clone());
    }
    if let Some(err) = child.stderr.take() {
        copy_output(err, seen.clone());
    }
    let auth_url = capture_login_url(&mut child, &seen).await;
    let Some(auth_url) = auth_url else {
        drop(stdin);
        if let Some(t) = ticks {
            kill_tree(pid, t);
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
        return Err(AccountError::Unavailable(
            "agy acp --login did not print a Google sign-in URL in time".into(),
        ));
    };
    let login = uuid::Uuid::new_v4().simple().to_string();
    let login_id = format!("agy_{}", &login[..12]);
    lock_pending().insert(
        login_id.clone(),
        PendingLogin {
            account_id: account_id.clone(),
            label: label.clone(),
            app_data_dir,
            stdin,
            child,
            pid,
            ticks,
            created_at: Instant::now(),
        },
    );
    Ok(AccountLoginStart {
        login_id,
        account_id,
        label,
        auth_url,
        instructions: LOGIN_INSTRUCTIONS.into(),
    })
}

/// Reads the sign-in process's output until it shows the Google link, until the process ends, or
/// until [`LOGIN_CAPTURE`] has passed — whichever comes first. Nothing of the output is kept beyond
/// the link.
async fn capture_login_url(child: &mut Child, seen: &Arc<Mutex<String>>) -> Option<String> {
    let until = tokio::time::Instant::now() + LOGIN_CAPTURE;
    loop {
        if let Some(url) = extract_google_oauth_url(&snapshot(seen)) {
            return Some(url);
        }
        match child.try_wait() {
            Ok(Some(_)) => {
                // The pipes may still hold what the process wrote before it ended.
                tokio::time::sleep(SETTLE).await;
                return extract_google_oauth_url(&snapshot(seen));
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(error = %e, "the Antigravity sign-in process could not be polled");
                return None;
            }
        }
        if tokio::time::Instant::now() >= until {
            return None;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Copies one pipe of the sign-in process into `into`, up to [`OUTPUT_CAP`], until it closes: the
/// process outlives the answer and waits for the owner, and a pipe it cannot write to would stop it.
fn copy_output<R: AsyncRead + Unpin + Send + 'static>(mut read: R, into: Arc<Mutex<String>>) {
    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        loop {
            match read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => append(&into, &buf[..n]),
            }
        }
    });
}

fn append(into: &Mutex<String>, bytes: &[u8]) {
    let mut kept = into.lock().unwrap_or_else(|p| p.into_inner());
    for ch in String::from_utf8_lossy(bytes).chars() {
        if kept.len() + ch.len_utf8() > OUTPUT_CAP {
            return;
        }
        kept.push(ch);
    }
}

fn snapshot(seen: &Mutex<String>) -> String {
    seen.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Hands the owner's answer to the waiting sign-in process: one line, then the pipe closed, so the
/// CLI reads it as the end of what it waits for.
async fn write_code(stdin: &mut ChildStdin, code: &str) -> std::io::Result<()> {
    stdin.write_all(format!("{code}\n").as_bytes()).await?;
    stdin.flush().await
}

/// Finishes a sign-in the owner started, with the authorization code or the callback URL they paste.
/// The account is kept in the manifest and becomes the active one.
pub async fn complete_account_login(
    login_id: &str,
    code_or_url: &str,
) -> Result<AccountLoginComplete, AccountError> {
    prune_pending();
    let code = code_or_url.trim();
    if code.is_empty() {
        return Err(AccountError::BadRequest(
            "paste the authorization code or the callback URL the Google sign-in landed on".into(),
        ));
    }
    if code.len() > CODE_MAX || code.contains(['\r', '\n']) {
        return Err(AccountError::BadRequest(
            "the pasted answer is too long or holds a line break".into(),
        ));
    }
    let home = home_dir();
    if home.as_os_str().is_empty() {
        return Err(AccountError::Internal(
            "HOME is not set: no Antigravity profile can be signed into".into(),
        ));
    }
    let Some(bin) = find_bin() else {
        return Err(AccountError::Unavailable(
            "the Antigravity CLI (`agy`) is not installed on this host".into(),
        ));
    };
    let mut pending = lock_pending().remove(login_id.trim()).ok_or_else(|| {
        AccountError::NotFound("Sign-in session expired or unknown; start a new sign-in".into())
    })?;
    let account_id = pending.account_id.clone();
    let label = pending.label.clone();
    let app_data_dir = pending.app_data_dir.clone();
    let pid = pending.pid;
    let ticks = pending.ticks;
    let written = write_code(&mut pending.stdin, code).await;
    drop(pending.stdin);
    if let Err(e) = written {
        if let Some(t) = ticks {
            kill_tree(pid, t);
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), pending.child.wait()).await;
        return Err(AccountError::Unavailable(format!(
            "cannot hand the answer to `agy acp --login`: {e}"
        )));
    }
    // The CLI ends when it has the account; the token on disk is what proves it did.
    let waited = tokio::time::timeout(CODE_WAIT, pending.child.wait()).await;
    if !matches!(&waited, Ok(Ok(_))) {
        if let Some(t) = ticks {
            kill_tree(pid, t);
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), pending.child.wait()).await;
        let why = match &waited {
            Ok(Err(e)) => format!("`agy acp --login` could not finish: {e}"),
            _ => "the Google sign-in did not finish in time".to_string(),
        };
        return Err(AccountError::Unavailable(format!(
            "{why}; start a new sign-in and paste the answer again"
        )));
    }
    if !token_path(&home, &app_data_dir).exists() {
        return Err(AccountError::BadRequest(
            "Google sign-in did not complete — check that you pasted the full authorization code \
             or callback URL and try again."
                .into(),
        ));
    }
    let mut email = discover_email(&home, &app_data_dir);
    if email.is_none() {
        // The CLI states the account in its own log when a session runs, so one short run is what
        // fills the address in. Nothing of that run's output is kept or returned.
        warm_auth_log(&home, &bin, &account_id, &app_data_dir).await;
        email = discover_email(&home, &app_data_dir);
    }
    let entry = {
        let _guard = lock_manifest();
        let mut manifest = load_account_manifest(&home);
        let existing_idx = manifest
            .accounts
            .iter()
            .position(|e| e.entry.id == account_id);
        let added_at = existing_idx
            .and_then(|i| manifest.accounts[i].entry.added_at.clone())
            .unwrap_or_else(crate::now_iso);
        let generic = is_generic_label(&label);
        // A profile that was labelled before its account was known is called by its address now.
        let shown = match email.as_deref() {
            Some(email) if generic => email.to_string(),
            _ => label.clone(),
        };
        let entry = AccountEntry {
            id: account_id.clone(),
            label: shown,
            email,
            app_data_dir: app_data_dir.clone(),
            signed_in: true,
            active: false,
            is_default: account_id == DEFAULT_ACCOUNT_ID,
            added_at: Some(added_at),
        };
        let stored = StoredAccount {
            entry: entry.clone(),
            exhausted_until: None,
            reason: None,
            last_used: existing_idx.and_then(|i| manifest.accounts[i].last_used.clone()),
            run_timestamps: existing_idx
                .map(|i| manifest.accounts[i].run_timestamps.clone())
                .unwrap_or_default(),
            usage: existing_idx.and_then(|i| manifest.accounts[i].usage.clone()),
        };
        match existing_idx {
            Some(at) => manifest.accounts[at] = stored,
            None => manifest.accounts.push(stored),
        }
        save_account_manifest(&home, &manifest)?;
        entry
    };
    clear_registered_signed_out(&account_id);
    refresh_registered_models();
    let listing = list_accounts_at(&home, find_bin().is_some())?;
    let account = listing
        .accounts
        .iter()
        .find(|e| e.id == account_id)
        .cloned()
        .unwrap_or(entry);
    Ok(AccountLoginComplete {
        account,
        active_id: listing.active_id,
        accounts: listing.accounts,
    })
}

/// Runs `agy acp --stdio` for a moment so the CLI writes the account it signed in as to the profile's
/// log, which is where [`discover_email`] reads it from. The run ends as soon as the address is there
/// or [`PROBE`] has passed; nothing of its output is kept.
async fn warm_auth_log(home: &Path, bin: &Path, account_id: &str, app_data_dir: &str) {
    let Ok(mut child) = tokio::process::Command::new(bin)
        .args(["acp", "--stdio", "--app-data-dir", app_data_dir])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .envs(crate::env::scrubbed_env(&[]))
        .envs(keyring_env_for(account_id, app_data_dir))
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
    else {
        return;
    };
    let pid = child.id().unwrap_or_default();
    let ticks = start_ticks(pid);
    // Both pipes are read and dropped: a probe that fills one and is never read would block the CLI.
    let drained = Arc::new(Mutex::new(String::new()));
    if let Some(out) = child.stdout.take() {
        copy_output(out, drained.clone());
    }
    if let Some(err) = child.stderr.take() {
        copy_output(err, drained.clone());
    }
    let Some(mut stdin) = child.stdin.take() else {
        if let Some(t) = ticks {
            kill_tree(pid, t);
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
        return;
    };
    // The two requests a session needs, and nothing else: the CLI states the account it signed in as
    // once a session runs, and that is what fills the address in.
    let requests = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
                "clientInfo": {"name": "lucina-agentd", "version": env!("CARGO_PKG_VERSION")},
            },
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {"cwd": probe_cwd(), "mcpServers": []},
        })
        .to_string(),
    ];
    let written = write_lines(&mut stdin, &requests).await;
    drop(stdin);
    if let Err(e) = written {
        tracing::debug!(
            error = %e,
            "the Antigravity probe run could not be handed its requests"
        );
    }
    let until = tokio::time::Instant::now() + PROBE;
    while tokio::time::Instant::now() < until {
        if discover_email(home, app_data_dir).is_some() {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    if let Some(t) = ticks {
        kill_tree(pid, t);
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}

/// Hands a run its requests, one JSON line each, then closes the pipe: an agent reads a line at a
/// time and ends when the line stops coming.
async fn write_lines(stdin: &mut ChildStdin, lines: &[String]) -> std::io::Result<()> {
    for line in lines {
        stdin.write_all(line.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
    }
    stdin.flush().await
}

/// A directory a probe session can run in: the owner's home, or wherever the daemon runs.
fn probe_cwd() -> String {
    let home = home_dir();
    if !home.as_os_str().is_empty() && home.is_dir() {
        return home.to_string_lossy().into_owned();
    }
    std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".to_string())
}

/// Makes one account the active one: the profile directory a run gets from the next session on. An
/// account with no sign-in on this host is refused rather than switched to.
pub fn switch_account(account_id: &str) -> Result<AccountsSnapshot, AccountError> {
    switch_account_at(&home_dir(), account_id)
}

/// [`switch_account`] for a given home.
pub fn switch_account_at(home: &Path, account_id: &str) -> Result<AccountsSnapshot, AccountError> {
    if home.as_os_str().is_empty() {
        return Err(AccountError::Internal(
            "HOME is not set: no Antigravity profile can be found".into(),
        ));
    }
    let want = account_id.trim();
    if want.is_empty() {
        return Err(AccountError::BadRequest("no account id was given".into()));
    }
    let (_, accounts) = discover(home);
    let entry = accounts
        .iter()
        .find(|e| e.id == want)
        .ok_or_else(|| AccountError::NotFound(format!("no Antigravity account `{want}`")))?;
    if !entry.signed_in {
        return Err(AccountError::BadRequest(format!(
            "`{want}` has no Google sign-in on this host; finish a sign-in for it first"
        )));
    }
    {
        let _guard = lock_manifest();
        let mut manifest = load_account_manifest(home);
        manifest.active_id = Some(want.to_string());
        save_account_manifest(home, &manifest)?;
    }
    list_accounts_at(home, find_bin().is_some())
}

/// Removes one account: its profile directory under `~/.gemini/`, and its place in the manifest. The
/// host's own profile is never removed here, and neither is an account that is not an isolated one.
pub fn remove_account(account_id: &str) -> Result<AccountsSnapshot, AccountError> {
    remove_account_at(&home_dir(), account_id)
}

/// [`remove_account`] for a given home.
pub fn remove_account_at(home: &Path, account_id: &str) -> Result<AccountsSnapshot, AccountError> {
    if home.as_os_str().is_empty() {
        return Err(AccountError::Internal(
            "HOME is not set: no Antigravity profile can be found".into(),
        ));
    }
    let want = account_id.trim();
    if want.is_empty() {
        return Err(AccountError::BadRequest("no account id was given".into()));
    }
    if want == DEFAULT_ACCOUNT_ID {
        return Err(AccountError::BadRequest(
            "The host default Antigravity profile cannot be deleted here; add or switch to another \
             Google account instead."
                .into(),
        ));
    }
    let (_, accounts) = discover(home);
    let entry = accounts
        .iter()
        .find(|e| e.id == want)
        .ok_or_else(|| AccountError::NotFound(format!("no Antigravity account `{want}`")))?;
    // Only an isolated profile directory is removed, never the host's own: the name has to be one
    // `agy` would take, and hold no `/` and no `..`.
    let isolated = entry
        .app_data_dir
        .strip_prefix(ACCOUNT_DIR_PREFIX)
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/') && !rest.contains(".."));
    if !isolated {
        return Err(AccountError::BadRequest(format!(
            "`{want}` is not an isolated Antigravity profile, so it is not removed here"
        )));
    }
    let profile = home.join(GEMINI_DIR).join(&entry.app_data_dir);
    if profile.is_dir() {
        std::fs::remove_dir_all(&profile).map_err(|e| {
            AccountError::Internal(format!("cannot remove {}: {e}", profile.display()))
        })?;
    }
    {
        let _guard = lock_manifest();
        let mut manifest = load_account_manifest(home);
        manifest.accounts.retain(|e| e.entry.id != want);
        if manifest.active_id.as_deref() == Some(want) {
            manifest.active_id = None;
        }
        save_account_manifest(home, &manifest)?;
    }
    list_accounts_at(home, find_bin().is_some())
}

/// Clears any runtime signed-out marker for `account_id` on every live provider after a fresh login.
fn clear_registered_signed_out(account_id: &str) {
    let live: Vec<Arc<AntigravityProvider>> = {
        let guard = providers().lock().unwrap_or_else(|p| p.into_inner());
        guard.iter().filter_map(Weak::upgrade).collect()
    };
    for provider in live {
        provider.pool.clear_signed_out(account_id);
    }
}

/// Why an account could not be picked for a session.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PickError {
    #[error("unknown Antigravity account `{0}`")]
    UnknownAccount(String),
    #[error("ambiguous Antigravity account `{want}`: matches {matches}")]
    AmbiguousAccount { want: String, matches: String },
    #[error("Antigravity account `{0}` is signed out; sign in first")]
    SignedOut(String),
    #[error("Antigravity account `{account}` is held until {until} ({reason})")]
    Held {
        account: String,
        until: String,
        reason: String,
    },
    #[error("no signed-in Antigravity account on this host")]
    NoneSignedIn,
    #[error("all Antigravity accounts are held until {earliest_until} ({reason})")]
    AllHeld {
        earliest_until: String,
        reason: String,
    },
    #[error("all Antigravity accounts are full (max {max_per_account} running per account)")]
    AllFull { max_per_account: usize },
    #[error("Antigravity account `{account}` is full ({running}/{max_per_account} running)")]
    AccountFull {
        account: String,
        running: usize,
        max_per_account: usize,
    },
    #[error("{0}")]
    Internal(String),
}

/// Finds a single account matching `want` by exact id, then case-insensitive label, then
/// case-insensitive email.
pub fn find_named_account<'a>(
    accounts: &'a [AccountView],
    want: &str,
) -> Result<&'a AccountView, PickError> {
    let want = want.trim();
    if want.is_empty() {
        return Err(PickError::UnknownAccount(String::new()));
    }
    if let Some(exact) = accounts.iter().find(|a| a.entry.id == want) {
        return Ok(exact);
    }
    let by_label: Vec<&AccountView> = accounts
        .iter()
        .filter(|a| a.entry.label.eq_ignore_ascii_case(want))
        .collect();
    match by_label.as_slice() {
        [one] => return Ok(*one),
        many if many.len() > 1 => {
            let ids = many
                .iter()
                .map(|a| a.entry.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(PickError::AmbiguousAccount {
                want: want.to_string(),
                matches: ids,
            });
        }
        _ => {}
    }
    let by_email: Vec<&AccountView> = accounts
        .iter()
        .filter(|a| {
            a.entry
                .email
                .as_deref()
                .is_some_and(|em| em.eq_ignore_ascii_case(want))
        })
        .collect();
    match by_email.as_slice() {
        [one] => Ok(*one),
        many if many.len() > 1 => {
            let ids = many
                .iter()
                .map(|a| a.entry.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(PickError::AmbiguousAccount {
                want: want.to_string(),
                matches: ids,
            })
        }
        _ => Err(PickError::UnknownAccount(want.to_string())),
    }
}

/// Default hold duration when a quota error does not carry a reset time (5 hours).
pub const DEFAULT_QUOTA_HOLD_HOURS: i64 = 5;
/// Maximum same-account retries on a temporary rate limit.
pub const MAX_RATE_LIMIT_RETRIES: u8 = 2;
/// One sentence appended to the original task when continuing on another Antigravity account in
/// the same directory.
pub const CONTINUATION_SENTENCE: &str = "The work so far is already in this directory (check `git status` and `git log`); pick up from there and finish the task.";

/// Classification of an Antigravity turn failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountErrorKind {
    /// Out of quota: hold the account until `until`, persist `exhaustedUntil` + `reason`, and
    /// continue on another account.
    OutOfQuota {
        until: DateTime<Utc>,
        reason: String,
    },
    /// Temporarily rate-limited: retry on the same account after `retry_after` (at most twice).
    RateLimited {
        retry_after: Duration,
        reason: String,
    },
    /// Signed out / authentication expired: stop using this account until signed in again.
    SignedOut { reason: String },
    /// Anything else (task failure, build error, etc.): changes nothing on the account.
    Other,
}

fn error_summary(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("unknown error")
        .chars()
        .take(200)
        .collect()
}

/// Parses an explicit reset time from an error message: RFC 3339 / human `resets ...` forms from
/// [`crate::manager::breaker::parse_reset`], or relative `resets in/after Xh Ym Zs`.
pub fn parse_reset_time(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if let Some(t) = crate::manager::parse_reset(text, now) {
        return Some(t);
    }
    let rel = regex::Regex::new(
        r"(?i)resets?\s+(?:in|after)\s+(?:(\d+)\s*h(?:ours?|rs?)?\s*)?(?:(\d+)\s*m(?:in(?:utes?|s)?)?\s*)?(?:(\d+)\s*s(?:ec(?:onds?|s)?)?)?",
    )
    .ok()?;
    let caps = rel.captures(text)?;
    let h: i64 = caps
        .get(1)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    let m: i64 = caps
        .get(2)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    let s: i64 = caps
        .get(3)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    let total = h
        .saturating_mul(3600)
        .saturating_add(m.saturating_mul(60))
        .saturating_add(s);
    if total > 0 {
        Some(now + chrono::Duration::seconds(total))
    } else {
        None
    }
}

/// Parses a retry-after backoff duration from a temporary rate-limit message (e.g.
/// `retry after 30s`, `retry-after: 500ms`, `try again in 2m`). Bare numbers mean seconds.
pub fn parse_retry_after(text: &str) -> Option<Duration> {
    let re = regex::Regex::new(
        r"(?i)(?:retry[-_ ]?after|try again in)\s*[:=]?\s*(\d+)\s*(ms|milliseconds?|s|sec(?:onds?|s)?|m|min(?:utes?|s)?|h|hours?|hrs?)?",
    )
    .ok()?;
    let caps = re.captures(text)?;
    let n: u64 = caps.get(1)?.as_str().parse().ok()?;
    let unit = caps
        .get(2)
        .map(|u| u.as_str().to_ascii_lowercase())
        .unwrap_or_else(|| "s".into());
    let dur = if unit.starts_with("ms") || unit.starts_with("milli") {
        Duration::from_millis(n)
    } else if unit.starts_with('h') {
        Duration::from_secs(n.saturating_mul(3600))
    } else if unit.starts_with('m') {
        Duration::from_secs(n.saturating_mul(60))
    } else {
        Duration::from_secs(n)
    };
    Some(dur)
}

/// Classifies an Antigravity turn error into out-of-quota, temporary rate limit, signed-out, or
/// other.
///
/// Wordings grounded in existing code/tests:
/// - Auth: `breaker.rs` (`failed to authenticate`, `not logged in`, `oauth session expired`,
///   `please sign in`, `session token is invalid`, `401 unauthorized`), `qoder.rs` (`401`).
/// - Quota: real `agy` sample from VS-R544 (`Individual quota reached. Please upgrade your
///   subscription to increase your limits. Resets in 95h6m4s.`), `acp.rs`
///   (`upgrade your plan to continue`, `you have exceeded your monthly quota`,
///   `you've hit your usage limit`, `you have hit your usage limit`, `usage limit reached`),
///   `turn_watch.rs` (`free usage limit reached`, `usage limit`, `insufficient balance`,
///   `insufficient_quota`, `quota exceeded`, `exceeded your current quota`, `payment required`),
///   `lane.rs` (`you've hit your weekly limit`, `you've hit your session limit`), `breaker.rs`
///   (`code: quota`, `credits`, `billing`).
/// - Rate limit: `turn_watch.rs` (`rate limit`, `too many requests`), `breaker.rs`
///   (`rate-limit`, `rate_limit`, `429`, `retry after`).
/// - Google/Antigravity API wordings with no captured real `agy` sample in the repo yet:
///   `resource_exhausted`, `quota_exhausted`, `out of quota`, `quota limit`,
///   `model_capacity_exhausted`, `temporarily overloaded`, `unauthenticated`, `invalid_grant`,
///   `login required`, `authentication required`, `try again in`.
pub fn classify_error(text: &str, now: DateTime<Utc>) -> AccountErrorKind {
    let lower = text.to_ascii_lowercase();
    let reason = error_summary(text);

    const SIGNED_OUT: &[&str] = &[
        "failed to authenticate",
        "not logged in",
        "oauth session expired",
        "please sign in",
        "sign in again",
        "session token is invalid",
        "login required",
        "authentication required",
        "unauthenticated",
        "invalid_grant",
        "http 401",
        "401 unauthorized",
        "status 401",
    ];
    if SIGNED_OUT.iter().any(|p| lower.contains(p)) {
        return AccountErrorKind::SignedOut { reason };
    }

    const QUOTA: &[&str] = &[
        "individual quota reached",
        "upgrade your subscription to increase your limits",
        "code: quota",
        "quota_exhausted",
        "quota exceeded",
        "insufficient_quota",
        "exceeded your current quota",
        "exceeded your monthly quota",
        "out of quota",
        "quota limit",
        "you've hit your usage limit",
        "you have hit your usage limit",
        "you've hit your weekly limit",
        "you've hit your session limit",
        "free usage limit reached",
        "usage limit reached",
        "usage limit",
        "upgrade your plan to continue",
        "credit limit",
        "credits exhausted",
        "insufficient balance",
        "payment required",
        "billing",
    ];
    const RATE_LIMIT: &[&str] = &[
        "rate limit",
        "rate-limit",
        "rate_limit",
        "too many requests",
        "http 429",
        "status 429",
        "retry after",
        "retry-after",
        "retry_after",
        "try again in",
        "model_capacity_exhausted",
        "temporarily overloaded",
        "overloaded",
    ];

    let retry_after = parse_retry_after(text);
    let explicit_reset = parse_reset_time(text, now);
    let has_quota = QUOTA.iter().any(|p| lower.contains(p));
    let has_resource_exhausted = lower.contains("resource_exhausted");
    let has_rate_limit = RATE_LIMIT.iter().any(|p| lower.contains(p));

    // A short retry_after (<= 5 min) with no explicit quota exhaustion phrase is a temporary
    // rate limit (including a transient RESOURCE_EXHAUSTED with a short backoff).
    let short_backoff = retry_after.is_some_and(|d| d <= Duration::from_secs(300));
    if has_quota || (has_resource_exhausted && !short_backoff) {
        let until = explicit_reset
            .unwrap_or_else(|| now + chrono::Duration::hours(DEFAULT_QUOTA_HOLD_HOURS));
        return AccountErrorKind::OutOfQuota { until, reason };
    }
    if has_rate_limit || has_resource_exhausted {
        if let Some(reset) = explicit_reset {
            if reset > now + chrono::Duration::minutes(5) {
                return AccountErrorKind::OutOfQuota {
                    until: reset,
                    reason,
                };
            }
        }
        if let Some(d) = retry_after {
            if d > Duration::from_secs(300) {
                let until = now
                    + chrono::Duration::from_std(d)
                        .unwrap_or_else(|_| chrono::Duration::hours(DEFAULT_QUOTA_HOLD_HOURS));
                return AccountErrorKind::OutOfQuota { until, reason };
            }
            return AccountErrorKind::RateLimited {
                retry_after: d,
                reason,
            };
        }
        return AccountErrorKind::RateLimited {
            retry_after: Duration::from_secs(5),
            reason,
        };
    }

    AccountErrorKind::Other
}

/// Parses an RFC 3339 timestamp as UTC.
fn parse_rfc3339(raw: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw?)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// Whether `acc` is currently held out of quota at `now`.
pub fn is_held(acc: &AccountView, now: DateTime<Utc>) -> bool {
    parse_rfc3339(acc.exhausted_until.as_deref()).is_some_and(|u| u > now)
}

/// Finds a specific usage bucket by id (case-insensitive) inside `usage`.
pub fn find_usage_bucket<'a>(usage: &'a UsageView, id: &str) -> Option<&'a UsageBucket> {
    usage
        .groups
        .iter()
        .flat_map(|g| g.buckets.iter())
        .find(|b| b.id.eq_ignore_ascii_case(id))
}

/// Whether `acc` has less than 3% left (or is disabled) on either `gemini-weekly` or `gemini-5h`.
/// The 3p / other-makers group is never used here (owner rule: Gemini models only).
pub fn has_low_gemini_quota(acc: &AccountView, now: DateTime<Utc>) -> bool {
    let Some(usage) = acc.usage.as_ref() else {
        return false;
    };
    for id in ["gemini-weekly", "gemini-5h"] {
        if let Some(b) = find_usage_bucket(usage, id) {
            let reset_passed = parse_rfc3339(b.reset_time.as_deref()).is_some_and(|t| t <= now);
            if !reset_passed && (b.disabled || b.remaining_fraction < LOW_QUOTA_THRESHOLD) {
                return true;
            }
        }
    }
    false
}

/// Whether a Gemini bucket (`gemini-weekly` or `gemini-5h`) is completely exhausted or disabled
/// and has not yet passed its reset time.
pub fn is_gemini_usage_exhausted(acc: &AccountView, now: DateTime<Utc>) -> bool {
    let Some(usage) = acc.usage.as_ref() else {
        return false;
    };
    for id in ["gemini-weekly", "gemini-5h"] {
        if let Some(b) = find_usage_bucket(usage, id) {
            let reset_passed = parse_rfc3339(b.reset_time.as_deref()).is_some_and(|t| t <= now);
            if !reset_passed && (b.disabled || b.remaining_fraction <= 0.0) {
                return true;
            }
        }
    }
    false
}

/// Next renewal time for the `gemini-weekly` bucket when known (in UTC).
pub fn gemini_weekly_reset(acc: &AccountView) -> Option<DateTime<Utc>> {
    let usage = acc.usage.as_ref()?;
    let bucket = find_usage_bucket(usage, "gemini-weekly")?;
    parse_rfc3339(bucket.reset_time.as_deref())
}

/// Earliest future renewal time for an account that is held or out of Gemini quota.
pub fn account_renewal_at(acc: &AccountView, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let mut best: Option<DateTime<Utc>> = None;
    let mut consider = |dt: DateTime<Utc>| {
        if dt > now && best.is_none_or(|b| dt < b) {
            best = Some(dt);
        }
    };
    if let Some(dt) = parse_rfc3339(acc.exhausted_until.as_deref()) {
        consider(dt);
    }
    if let Some(usage) = acc.usage.as_ref() {
        for id in ["gemini-weekly", "gemini-5h"] {
            if let Some(b) = find_usage_bucket(usage, id) {
                if b.disabled || b.remaining_fraction <= 0.0 {
                    if let Some(dt) = parse_rfc3339(b.reset_time.as_deref()) {
                        consider(dt);
                    }
                }
            }
        }
    }
    best
}

/// Pure account-selection decision for a new Antigravity session.
///
/// - When `requested` is `Some`, finds that account by id, label, or email and refuses it if it
///   is unknown, ambiguous, signed out, held, or at `max_per_account`.
/// - When `requested` is `None`, considers all signed-in accounts not in `exclude_ids` and not
///   held, with `running.count < max_per_account`, and orders them by:
///   1. low Gemini quota (< 3% of `gemini-weekly` or `gemini-5h`, or disabled) taken last,
///   2. host default profile last when `cfg.keep_host_profile_for_owner` is enabled,
///   3. fewest running sessions,
///   4. soonest `gemini-weekly` renewal first (what is left is lost at renewal),
///   5. `preferred_id` (set by `switch`) preferred on ties,
///   6. least recently used (`lastUsed` oldest first, never-used first),
///   7. deterministic id order.
pub fn choose_account<'a>(
    accounts: &'a [AccountView],
    requested: Option<&str>,
    exclude_ids: &[String],
    preferred_id: Option<&str>,
    cfg: AntigravityConfig,
    now: DateTime<Utc>,
) -> Result<&'a AccountView, PickError> {
    if let Some(want) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        let acc = find_named_account(accounts, want)?;
        if !acc.entry.signed_in {
            return Err(PickError::SignedOut(want.to_string()));
        }
        if is_held(acc, now) {
            return Err(PickError::Held {
                account: acc.entry.label.clone(),
                until: acc.exhausted_until.clone().unwrap_or_default(),
                reason: acc
                    .reason
                    .clone()
                    .unwrap_or_else(|| "out of quota".to_string()),
            });
        }
        if cfg.max_per_account > 0 && acc.running.count >= cfg.max_per_account {
            return Err(PickError::AccountFull {
                account: acc.entry.label.clone(),
                running: acc.running.count,
                max_per_account: cfg.max_per_account,
            });
        }
        return Ok(acc);
    }

    let signed_in: Vec<&AccountView> = accounts.iter().filter(|a| a.entry.signed_in).collect();
    if signed_in.is_empty() {
        return Err(PickError::NoneSignedIn);
    }
    let candidates: Vec<&AccountView> = signed_in
        .iter()
        .copied()
        .filter(|a| !exclude_ids.iter().any(|x| x == &a.entry.id))
        .collect();
    let not_held: Vec<&AccountView> = candidates
        .iter()
        .copied()
        .filter(|a| !is_held(a, now))
        .collect();
    if not_held.is_empty() {
        let held_source = if candidates.is_empty() {
            &signed_in
        } else {
            &candidates
        };
        if let Some((earliest_dt, acc)) = held_source
            .iter()
            .filter_map(|a| parse_rfc3339(a.exhausted_until.as_deref()).map(|dt| (dt, *a)))
            .filter(|(dt, _)| *dt > now)
            .min_by_key(|(dt, _)| *dt)
        {
            return Err(PickError::AllHeld {
                earliest_until: earliest_dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                reason: acc
                    .reason
                    .clone()
                    .unwrap_or_else(|| "out of quota".to_string()),
            });
        }
        return Err(PickError::AllHeld {
            earliest_until: now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            reason: "no other signed-in account is free".into(),
        });
    }

    let mut free: Vec<&AccountView> = not_held
        .into_iter()
        .filter(|a| cfg.max_per_account == 0 || a.running.count < cfg.max_per_account)
        .collect();
    if free.is_empty() {
        return Err(PickError::AllFull {
            max_per_account: cfg.max_per_account,
        });
    }
    free.sort_by(|a, b| {
        let low_a = has_low_gemini_quota(a, now);
        let low_b = has_low_gemini_quota(b, now);
        let host_a = cfg.keep_host_profile_for_owner && a.is_host_profile;
        let host_b = cfg.keep_host_profile_for_owner && b.is_host_profile;
        let reset_a = gemini_weekly_reset(a);
        let reset_b = gemini_weekly_reset(b);
        let pref_a = preferred_id != Some(a.entry.id.as_str());
        let pref_b = preferred_id != Some(b.entry.id.as_str());
        let used_a = parse_rfc3339(a.last_used.as_deref());
        let used_b = parse_rfc3339(b.last_used.as_deref());
        low_a
            .cmp(&low_b)
            .then_with(|| host_a.cmp(&host_b))
            .then_with(|| a.running.count.cmp(&b.running.count))
            .then_with(|| (reset_a.is_none(), reset_a).cmp(&(reset_b.is_none(), reset_b)))
            .then_with(|| pref_a.cmp(&pref_b))
            .then_with(|| used_a.cmp(&used_b))
            .then_with(|| a.entry.id.cmp(&b.entry.id))
    });
    Ok(free[0])
}

/// Chosen account details bound to one Antigravity session for its whole life.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundAccount {
    pub id: String,
    pub label: String,
    pub email: Option<String>,
    pub app_data_dir: String,
}

#[derive(Default)]
struct PoolState {
    running: HashMap<String, usize>,
    signed_out_runtime: HashSet<String>,
    usage: HashMap<String, StoredUsage>,
    models: HashMap<String, Vec<AccountModelView>>,
    last_usage_attempt: HashMap<String, DateTime<Utc>>,
}

/// Whether an interactive Antigravity sign-in is currently waiting for the owner's code.
pub fn has_open_login() -> bool {
    prune_pending();
    !lock_pending().is_empty()
}

/// Tracks live running sessions per Antigravity account, usage polling, manifest persistence,
/// and account binding.
pub struct AccountPool {
    home: PathBuf,
    custom_home: bool,
    config: AntigravityConfig,
    clock: Clock,
    state: Mutex<PoolState>,
    usage_poll_lock: tokio::sync::Mutex<()>,
}

impl AccountPool {
    pub fn new(home: PathBuf, custom_home: bool, config: AntigravityConfig, clock: Clock) -> Self {
        Self {
            home,
            custom_home,
            config,
            clock,
            state: Mutex::new(PoolState::default()),
            usage_poll_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    pub fn config(&self) -> AntigravityConfig {
        self.config
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn running_count(&self, account_id: &str) -> usize {
        self.lock_state()
            .running
            .get(account_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn acquire_running(&self, account_id: &str) {
        let mut st = self.lock_state();
        *st.running.entry(account_id.to_string()).or_default() += 1;
    }

    pub fn release_running(&self, account_id: &str) {
        let mut st = self.lock_state();
        if let Some(n) = st.running.get_mut(account_id) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                st.running.remove(account_id);
            }
        }
    }

    pub fn mark_signed_out(&self, account_id: &str) {
        self.lock_state()
            .signed_out_runtime
            .insert(account_id.to_string());
    }

    pub fn clear_signed_out(&self, account_id: &str) {
        self.lock_state().signed_out_runtime.remove(account_id);
    }

    pub fn is_signed_out_runtime(&self, account_id: &str) -> bool {
        self.lock_state().signed_out_runtime.contains(account_id)
    }

    pub fn classify_error(&self, text: &str) -> AccountErrorKind {
        classify_error(text, self.now())
    }

    /// Checks whether `model` is one of [`ALLOWED_MODELS`], the owner's rule for every way a run starts;
    /// `allowNonGemini` (off by default) lifts it.
    pub fn check_model(&self, model: Option<&str>) -> Result<(), String> {
        let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        let manifest = load_account_manifest(&self.home);
        let cfg = self.effective_config(&manifest);
        if cfg.allow_non_gemini || may_use_model(m) {
            return Ok(());
        }
        if is_gemini_model(m) {
            return Err(format!(
                "antigravity refuses `{m}` (owner rule: only {}); leave the model out and the run gets {DEFAULT_MODEL}",
                ALLOWED_MODELS.join(" and ")
            ));
        }
        Err(format!(
            "antigravity refuses non-Gemini model `{m}` (owner rule: Gemini models only; enable allowNonGemini to override)"
        ))
    }

    /// Stores a good usage snapshot in memory and persists it in the manifest.
    pub fn set_usage(&self, account_id: &str, usage: StoredUsage) {
        self.lock_state()
            .usage
            .insert(account_id.to_string(), usage.clone());
        if self.home.as_os_str().is_empty() {
            return;
        }
        let _guard = lock_manifest();
        let (mut manifest, discovered) = discover_stored(&self.home);
        if let Some(acc) = manifest
            .accounts
            .iter_mut()
            .find(|a| a.entry.id == account_id)
        {
            acc.usage = Some(usage);
        } else if let Some(mut disc) = discovered.into_iter().find(|a| a.entry.id == account_id) {
            disc.usage = Some(usage);
            manifest.accounts.push(disc);
        } else {
            return;
        }
        let _ = save_account_manifest(&self.home, &manifest);
    }

    /// Stores the per-account models discovered via `agy models`.
    pub fn set_account_models(&self, account_id: &str, models: Vec<AccountModelView>) {
        self.lock_state()
            .models
            .insert(account_id.to_string(), models);
    }

    /// Whether `account_id` is due for a usage poll: every 15 minutes while an agent runs on it,
    /// every 6 hours otherwise.
    pub fn usage_poll_due(&self, account_id: &str) -> bool {
        let now = self.now();
        let st = self.lock_state();
        let running = st.running.get(account_id).copied().unwrap_or(0) > 0;
        let interval = if running {
            chrono::Duration::seconds(USAGE_POLL_ACTIVE_SECS)
        } else {
            chrono::Duration::seconds(USAGE_POLL_IDLE_SECS)
        };
        match st.last_usage_attempt.get(account_id) {
            None => true,
            Some(prev) => now.signed_duration_since(*prev) >= interval,
        }
    }

    /// Polls `agy usage --json` (and `agy models` if not yet cached) for one signed-in account,
    /// serialized one at a time, capped at 25 s, and skipped whenever a sign-in is open.
    /// Keeps the last good answer on failure.
    pub async fn poll_account_usage(&self, bin: &Path, account_id: &str) -> bool {
        if has_open_login() || !bin.is_file() {
            return false;
        }
        let _poll_guard = self.usage_poll_lock.lock().await;
        if has_open_login() {
            return false;
        }
        let (app_data_dir, signed_in, need_models) = {
            let st = self.lock_state();
            let (_, stored) = discover_stored(&self.home);
            let Some(acc) = stored.into_iter().find(|a| a.entry.id == account_id) else {
                return false;
            };
            let need_models = !st.models.contains_key(account_id);
            (acc.entry.app_data_dir, acc.entry.signed_in, need_models)
        };
        if !signed_in {
            return false;
        }
        let checked_at = self.now();
        self.lock_state()
            .last_usage_attempt
            .insert(account_id.to_string(), checked_at);
        let fetched =
            fetch_usage_for_account(&self.home, bin, account_id, &app_data_dir, checked_at).await;
        let ok = if let Some(usage) = fetched {
            self.set_usage(account_id, usage);
            true
        } else {
            false
        };
        if need_models && !has_open_login() {
            if let Some(models) =
                fetch_models_for_account(&self.home, bin, account_id, &app_data_dir).await
            {
                self.set_account_models(account_id, models);
            }
        }
        ok
    }

    /// Polls every signed-in account sequentially (one at a time). When `force` is false, polls
    /// only accounts whose 15-minute (active) or 6-hour (idle) interval has elapsed.
    pub async fn poll_all_accounts(&self, bin: &Path, force: bool) {
        if has_open_login() || !bin.is_file() {
            return;
        }
        let ids: Vec<String> = {
            let (_, stored) = discover_stored(&self.home);
            stored
                .into_iter()
                .filter(|a| a.entry.signed_in)
                .map(|a| a.entry.id)
                .collect()
        };
        for id in ids {
            if has_open_login() {
                break;
            }
            if force || self.usage_poll_due(&id) {
                let _ = self.poll_account_usage(bin, &id).await;
            }
        }
    }

    /// Marks `account_id` out of quota until `until` with `reason`, persisted whole and renamed
    /// into `antigravity-accounts.json`.
    pub fn mark_exhausted(
        &self,
        account_id: &str,
        until: DateTime<Utc>,
        reason: &str,
    ) -> Result<(), AccountError> {
        if self.home.as_os_str().is_empty() {
            return Err(AccountError::Internal(
                "HOME is not set: no Antigravity profile can be found".into(),
            ));
        }
        let iso = until.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let _guard = lock_manifest();
        let (mut manifest, discovered) = discover_stored(&self.home);
        if let Some(acc) = manifest
            .accounts
            .iter_mut()
            .find(|a| a.entry.id == account_id)
        {
            acc.exhausted_until = Some(iso);
            acc.reason = Some(reason.to_string());
        } else if let Some(mut disc) = discovered.into_iter().find(|a| a.entry.id == account_id) {
            disc.exhausted_until = Some(iso);
            disc.reason = Some(reason.to_string());
            manifest.accounts.push(disc);
        } else {
            return Err(AccountError::NotFound(format!(
                "no Antigravity account `{account_id}`"
            )));
        }
        save_account_manifest(&self.home, &manifest)
    }

    /// Earliest `exhaustedUntil` among currently held signed-in accounts, with its reason.
    pub fn earliest_reset(&self) -> Option<(DateTime<Utc>, String)> {
        let now = self.now();
        let view = self.list_view(true).ok()?;
        view.accounts
            .into_iter()
            .filter(|a| a.entry.signed_in)
            .filter_map(|a| {
                let dt = parse_rfc3339(a.exhausted_until.as_deref())?;
                (dt > now).then(|| (dt, a.reason.unwrap_or_else(|| "out of quota".to_string())))
            })
            .min_by_key(|(dt, _)| *dt)
    }

    /// Stamps `lastUsed` and appends a weekly run timestamp on `account_id` in the manifest
    /// atomically (creating an entry for the discovered host default profile when needed so its
    /// `lastUsed` and `runsThisWeek` survive restarts).
    pub fn record_last_used(&self, account_id: &str, at: DateTime<Utc>) {
        if self.home.as_os_str().is_empty() {
            return;
        }
        let iso = at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let cutoff = at - chrono::Duration::days(7);
        let push_run = |acc: &mut StoredAccount| {
            acc.last_used = Some(iso.clone());
            acc.run_timestamps
                .retain(|ts| parse_rfc3339(Some(ts)).is_some_and(|dt| dt >= cutoff));
            acc.run_timestamps.push(iso.clone());
        };
        let _guard = lock_manifest();
        let (mut manifest, discovered) = discover_stored(&self.home);
        if let Some(acc) = manifest
            .accounts
            .iter_mut()
            .find(|a| a.entry.id == account_id)
        {
            push_run(acc);
        } else if let Some(mut disc) = discovered.into_iter().find(|a| a.entry.id == account_id) {
            push_run(&mut disc);
            manifest.accounts.push(disc);
        } else {
            return;
        }
        if let Err(e) = save_account_manifest(&self.home, &manifest) {
            tracing::warn!(account = %account_id, error = %e, "could not persist lastUsed");
        }
    }

    fn effective_config(&self, manifest: &AccountManifest) -> AntigravityConfig {
        AntigravityConfig {
            max_per_account: manifest
                .max_per_account
                .unwrap_or(self.config.max_per_account),
            keep_host_profile_for_owner: manifest
                .keep_host_profile_for_owner
                .unwrap_or(self.config.keep_host_profile_for_owner),
            allow_non_gemini: manifest
                .allow_non_gemini
                .unwrap_or(self.config.allow_non_gemini),
        }
    }

    fn build_snapshot(
        &self,
        st: &PoolState,
        has_bin: bool,
        for_picking: bool,
        running_agents: &HashMap<String, Vec<RunningAgentRef>>,
        fallback_models: &[AccountModelView],
    ) -> Result<(AccountManifest, AccountsView), AccountError> {
        if self.home.as_os_str().is_empty() {
            return Err(AccountError::Internal(
                "HOME is not set: no Antigravity profile can be found".into(),
            ));
        }
        let now = self.now();
        let cutoff = now - chrono::Duration::days(7);
        let (manifest, stored) = discover_stored(&self.home);
        let cfg = self.effective_config(&manifest);
        let active_id = manifest
            .active_id
            .clone()
            .filter(|id| stored.iter().any(|a| &a.entry.id == id))
            .or_else(|| {
                stored
                    .iter()
                    .find(|a| a.entry.signed_in)
                    .map(|a| a.entry.id.clone())
            })
            .unwrap_or_else(|| DEFAULT_ACCOUNT_ID.to_string());
        let accounts: Vec<AccountView> = stored
            .into_iter()
            .map(|mut s| {
                s.entry.active = s.entry.id == active_id;
                let preferred = s.entry.active;
                let host_profile = is_host_profile(&s.entry.id, &s.entry.app_data_dir);
                if for_picking && st.signed_out_runtime.contains(&s.entry.id) {
                    s.entry.signed_in = false;
                }
                let agents = running_agents.get(&s.entry.id).cloned().unwrap_or_default();
                let count = st
                    .running
                    .get(&s.entry.id)
                    .copied()
                    .unwrap_or(0)
                    .max(agents.len());
                let held_dt = parse_rfc3339(s.exhausted_until.as_deref()).filter(|dt| *dt > now);
                let held = held_dt.map(|_| HeldInfo {
                    until: s.exhausted_until.clone().unwrap_or_default(),
                    reason: s
                        .reason
                        .clone()
                        .unwrap_or_else(|| "out of quota".to_string()),
                });
                let exhausted_until = held.as_ref().map(|h| h.until.clone());
                let reason = held.as_ref().map(|h| h.reason.clone());
                let runs_this_week = s
                    .run_timestamps
                    .iter()
                    .filter(|ts| parse_rfc3339(Some(ts)).is_some_and(|dt| dt >= cutoff))
                    .count();
                let stored_usage = if s.entry.signed_in {
                    st.usage.get(&s.entry.id).or(s.usage.as_ref())
                } else {
                    None
                };
                let usage = stored_usage.map(|u| UsageView::from_stored(u, now));
                let models = st
                    .models
                    .get(&s.entry.id)
                    .cloned()
                    .unwrap_or_else(|| fallback_models.to_vec());
                AccountView {
                    entry: s.entry,
                    preferred,
                    is_host_profile: host_profile,
                    running: RunningView { count, agents },
                    runs_this_week,
                    held,
                    exhausted_until,
                    reason,
                    last_used: s.last_used,
                    models,
                    usage,
                }
            })
            .collect();
        let total = accounts.len();
        let signed_in = accounts.iter().filter(|a| a.entry.signed_in).count();
        let free_now = accounts
            .iter()
            .filter(|a| {
                a.entry.signed_in
                    && !is_held(a, now)
                    && !is_gemini_usage_exhausted(a, now)
                    && (cfg.max_per_account == 0 || a.running.count < cfg.max_per_account)
            })
            .count();
        let earliest_renewal = accounts
            .iter()
            .filter(|a| a.entry.signed_in && (is_held(a, now) || is_gemini_usage_exhausted(a, now)))
            .filter_map(|a| account_renewal_at(a, now))
            .min()
            .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        let view = AccountsView {
            provider: ID.into(),
            installed: has_bin,
            active_id: Some(active_id),
            summary: AccountsSummary {
                total,
                signed_in,
                free_now,
                earliest_renewal,
            },
            accounts,
        };
        Ok((manifest, view))
    }

    /// Lists every account with live runtime, usage, models, and summary.
    pub fn list_view(&self, has_bin: bool) -> Result<AccountsView, AccountError> {
        self.list_view_with_agents(has_bin, &HashMap::new(), &[])
    }

    /// Lists every account enriched with live running agent `(id, title)` refs and fallback models.
    pub fn list_view_with_agents(
        &self,
        has_bin: bool,
        running_agents: &HashMap<String, Vec<RunningAgentRef>>,
        fallback_models: &[AccountModelView],
    ) -> Result<AccountsView, AccountError> {
        let st = self.lock_state();
        let (_, view) =
            self.build_snapshot(&st, has_bin, false, running_agents, fallback_models)?;
        Ok(view)
    }

    /// Pre-flight check before creating an agent: verifies an account is eligible and has room.
    pub fn check_availability(&self, requested: Option<&str>) -> Result<(), PickError> {
        let st = self.lock_state();
        let (manifest, view) = self
            .build_snapshot(&st, true, true, &HashMap::new(), &[])
            .map_err(|e| PickError::Internal(e.to_string()))?;
        let cfg = self.effective_config(&manifest);
        let preferred = manifest.active_id.as_deref();
        choose_account(&view.accounts, requested, &[], preferred, cfg, self.now()).map(|_| ())
    }

    /// How many additional sessions can start right now on `requested` (or across all signed-in,
    /// non-held accounts when `requested` is `None`), used by the manager's FIFO queue admission.
    pub fn free_slots(&self, requested: Option<&str>) -> usize {
        let st = self.lock_state();
        let Ok((manifest, view)) = self.build_snapshot(&st, true, true, &HashMap::new(), &[])
        else {
            return 0;
        };
        let cfg = self.effective_config(&manifest);
        let now = self.now();
        if let Some(want) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            let Ok(acc) = find_named_account(&view.accounts, want) else {
                return 0;
            };
            if !acc.entry.signed_in || is_held(acc, now) {
                return 0;
            }
            if cfg.max_per_account == 0 {
                return usize::MAX;
            }
            return cfg.max_per_account.saturating_sub(acc.running.count);
        }
        let eligible = view
            .accounts
            .iter()
            .filter(|a| a.entry.signed_in && !is_held(a, now));
        if cfg.max_per_account == 0 {
            return if eligible.count() > 0 { usize::MAX } else { 0 };
        }
        eligible
            .map(|a| cfg.max_per_account.saturating_sub(a.running.count))
            .sum()
    }

    /// Atomically chooses an account and increments its `running` count so concurrent session
    /// creates spread evenly and never exceed `max_per_account`.
    fn pick_and_reserve(
        &self,
        requested: Option<&str>,
        exclude_ids: &[String],
    ) -> Result<BoundAccount, PickError> {
        let mut st = self.lock_state();
        let (manifest, view) = self
            .build_snapshot(&st, true, true, &HashMap::new(), &[])
            .map_err(|e| PickError::Internal(e.to_string()))?;
        let cfg = self.effective_config(&manifest);
        let preferred = manifest.active_id.as_deref();
        let chosen = choose_account(
            &view.accounts,
            requested,
            exclude_ids,
            preferred,
            cfg,
            self.now(),
        )?;
        let bound = BoundAccount {
            id: chosen.entry.id.clone(),
            label: chosen.entry.label.clone(),
            email: chosen.entry.email.clone(),
            app_data_dir: chosen.entry.app_data_dir.clone(),
        };
        *st.running.entry(bound.id.clone()).or_default() += 1;
        Ok(bound)
    }

    /// Resolves the account bound to a persisted session handle. A session keeps the exact profile
    /// directory it started with, across resumes and restarts.
    fn resolve_for_resume(
        &self,
        handle: &PersistenceHandle,
    ) -> Result<BoundAccount, ProviderError> {
        let meta = handle.metadata.as_ref();
        let saved_dir = meta
            .and_then(|m| m.get(META_APP_DATA_DIR))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let saved_id = meta
            .and_then(|m| m.get(META_ACCOUNT_ID))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let saved_label = meta
            .and_then(|m| m.get(META_ACCOUNT_LABEL))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(dir) = saved_dir {
            if !valid_app_data_dir(dir) {
                return Err(ProviderError::new(format!(
                    "Antigravity session has an invalid profile directory `{dir}`"
                )));
            }
            if !token_path(&self.home, dir).exists() {
                let name = saved_label.or(saved_id).unwrap_or(dir);
                return Err(ProviderError::new(format!(
                    "Antigravity account `{name}` is signed out; sign in again to resume this session"
                )));
            }
            let (_, stored) = discover_stored(&self.home);
            let matched = stored
                .iter()
                .find(|a| a.entry.app_data_dir == dir || saved_id == Some(a.entry.id.as_str()));
            let id = saved_id
                .map(str::to_string)
                .or_else(|| matched.map(|m| m.entry.id.clone()))
                .unwrap_or_else(|| {
                    if dir == DEFAULT_APP_DATA_DIR {
                        DEFAULT_ACCOUNT_ID.into()
                    } else {
                        dir.to_string()
                    }
                });
            let label = matched
                .map(|m| m.entry.label.clone())
                .or_else(|| saved_label.map(str::to_string))
                .unwrap_or_else(|| id.clone());
            let email = matched.and_then(|m| m.entry.email.clone());
            return Ok(BoundAccount {
                id,
                label,
                email,
                app_data_dir: dir.to_string(),
            });
        }
        // Legacy persisted session without account metadata: fall back to active profile.
        let dir = active_app_data_dir_at(&self.home);
        let (_, stored) = discover_stored(&self.home);
        let matched = stored.iter().find(|a| a.entry.app_data_dir == dir);
        let id = matched
            .map(|m| m.entry.id.clone())
            .unwrap_or_else(|| DEFAULT_ACCOUNT_ID.into());
        let label = matched
            .map(|m| m.entry.label.clone())
            .unwrap_or_else(|| DEFAULT_LABEL.into());
        let email = matched.and_then(|m| m.entry.email.clone());
        Ok(BoundAccount {
            id,
            label,
            email,
            app_data_dir: dir,
        })
    }

    /// Resolves an explicitly requested account (`--account` / `antigravity@<label>`), refusing
    /// unknown or signed-out accounts by name.
    pub fn resolve_named(&self, want: &str) -> Result<BoundAccount, PickError> {
        let st = self.lock_state();
        let (_, view) = self
            .build_snapshot(&st, true, true, &HashMap::new(), &[])
            .map_err(|e| PickError::Internal(e.to_string()))?;
        let acc = find_named_account(&view.accounts, want)?;
        if !acc.entry.signed_in {
            return Err(PickError::SignedOut(want.trim().to_string()));
        }
        Ok(BoundAccount {
            id: acc.entry.id.clone(),
            label: acc.entry.label.clone(),
            email: acc.entry.email.clone(),
            app_data_dir: acc.entry.app_data_dir.clone(),
        })
    }
}

/// A live Antigravity session bound to one specific Google account and profile directory for its
/// entire lifetime.
struct AntigravitySession {
    inner: Arc<dyn Session>,
    account: BoundAccount,
    pool: Arc<AccountPool>,
    turn_active: Arc<AtomicBool>,
}

impl AntigravitySession {
    fn new(
        inner: Arc<dyn Session>,
        account: BoundAccount,
        pool: Arc<AccountPool>,
        turn_active: Arc<AtomicBool>,
    ) -> Self {
        Self {
            inner,
            account,
            pool,
            turn_active,
        }
    }

    fn release_turn_slot(&self) {
        if self.turn_active.swap(false, Ordering::SeqCst) {
            self.pool.release_running(&self.account.id);
        }
    }
}

impl Drop for AntigravitySession {
    fn drop(&mut self) {
        self.release_turn_slot();
    }
}

#[async_trait]
impl Session for AntigravitySession {
    fn session_id(&self) -> String {
        self.inner.session_id()
    }

    async fn start_turn(
        &self,
        prompt: &str,
        client_message_id: Option<String>,
    ) -> Result<String, ProviderError> {
        if !self.turn_active.swap(true, Ordering::SeqCst) {
            self.pool.acquire_running(&self.account.id);
        }
        self.pool
            .record_last_used(&self.account.id, self.pool.now());
        match self.inner.start_turn(prompt, client_message_id).await {
            Ok(turn_id) => Ok(turn_id),
            Err(e) => {
                self.release_turn_slot();
                Err(e)
            }
        }
    }

    async fn steer(&self, prompt: &str, expected_turn_id: &str) -> Result<bool, ProviderError> {
        self.inner.steer(prompt, expected_turn_id).await
    }

    async fn interrupt(&self) -> Result<(), ProviderError> {
        self.inner.interrupt().await
    }

    async fn respond_permission(
        &self,
        request_id: &str,
        response: PermissionResponse,
    ) -> Result<(), ProviderError> {
        self.inner.respond_permission(request_id, response).await
    }

    fn out_of_band(&self, prompt: &str) -> Option<Vec<StreamEvent>> {
        self.inner.out_of_band(prompt)
    }

    async fn rewind(&self, rewind: &Rewind) -> Result<(), ProviderError> {
        self.inner.rewind(rewind).await
    }

    async fn close(&self) {
        self.inner.close().await;
        self.release_turn_slot();
    }

    fn runtime_info(&self) -> RuntimeInfo {
        let mut info = self.inner.runtime_info();
        let mut extra = info.extra.unwrap_or_default();
        extra.insert(META_ACCOUNT_ID.into(), json!(self.account.id));
        extra.insert(META_ACCOUNT_LABEL.into(), json!(self.account.label));
        extra.insert(META_APP_DATA_DIR.into(), json!(self.account.app_data_dir));
        info.extra = Some(extra);
        info
    }

    fn persistence(&self) -> PersistenceHandle {
        let mut handle = self.inner.persistence();
        let mut meta = handle.metadata.unwrap_or_default();
        meta.insert(META_ACCOUNT_ID.into(), json!(self.account.id));
        meta.insert(META_ACCOUNT_LABEL.into(), json!(self.account.label));
        meta.insert(META_APP_DATA_DIR.into(), json!(self.account.app_data_dir));
        handle.metadata = Some(meta);
        handle
    }

    fn current_mode(&self) -> Option<String> {
        self.inner.current_mode()
    }
}

/// Forwards ACP stream events while releasing the account's running slot as soon as a turn ends
/// and scheduling an asynchronous usage refresh for that account.
fn wrap_events(
    downstream: EventSink,
    pool: Arc<AccountPool>,
    bin: PathBuf,
    account_id: String,
    turn_active: Arc<AtomicBool>,
) -> EventSink {
    let (tx, mut rx) = unbounded_channel();
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            let ended = matches!(
                ev,
                StreamEvent::TurnCompleted { .. }
                    | StreamEvent::TurnFailed { .. }
                    | StreamEvent::TurnCanceled { .. }
            );
            if ended {
                if turn_active.swap(false, Ordering::SeqCst) {
                    pool.release_running(&account_id);
                }
                if !pool.custom_home && bin.is_file() {
                    let pool = pool.clone();
                    let bin = bin.clone();
                    let account_id = account_id.clone();
                    tokio::spawn(async move {
                        let _ = pool.poll_account_usage(&bin, &account_id).await;
                    });
                }
            }
            if downstream.send(ev).is_err() {
                break;
            }
        }
        if turn_active.swap(false, Ordering::SeqCst) {
            pool.release_running(&account_id);
        }
    });
    tx
}

/// The Antigravity CLI as an ACP agent, supporting multiple concurrent Google accounts side by side.
pub struct AntigravityProvider {
    pub bin: PathBuf,
    pub registry: Option<Registry>,
    /// What `agy models` answered last, refreshed off the request path.
    models: Arc<Mutex<ModelCacheState>>,
    pool: Arc<AccountPool>,
}

impl AntigravityProvider {
    /// The provider, with its first model list already being fetched: `lagent providers --json` right
    /// after the daemon starts shows the real models, not only the default one.
    pub fn new(bin: PathBuf, registry: Option<Registry>) -> Arc<Self> {
        let pool = Arc::new(AccountPool::new(
            home_dir(),
            false,
            AntigravityConfig::from_env(),
            system_clock(),
        ));
        let provider = Arc::new(Self {
            bin: bin.clone(),
            registry,
            models: Arc::new(Mutex::new(ModelCacheState::default())),
            pool,
        });
        register(&provider);
        kick_models(&provider.models, provider.bin.clone());
        provider
    }

    /// Constructs a provider with an explicit home directory, pool settings, and clock (for tests).
    pub fn new_with(
        bin: PathBuf,
        registry: Option<Registry>,
        home: PathBuf,
        config: AntigravityConfig,
        clock: Clock,
    ) -> Arc<Self> {
        let pool = Arc::new(AccountPool::new(home, true, config, clock));
        Arc::new(Self {
            bin,
            registry,
            models: Arc::new(Mutex::new(ModelCacheState::default())),
            pool,
        })
    }

    pub fn pool(&self) -> &Arc<AccountPool> {
        &self.pool
    }

    /// Fallback model list in [`AccountModelView`] form (from the provider's cached `agy models`).
    pub fn fallback_account_models(&self) -> Vec<AccountModelView> {
        advertised_with(&self.models, self.pool.config.allow_non_gemini)
            .into_iter()
            .map(|m| {
                let lower = m.id.to_ascii_lowercase();
                let thinking_levels = AGY_THINKING_LEVELS
                    .iter()
                    .find(|lvl| lower.ends_with(&format!("-{lvl}")))
                    .map(|lvl| vec![(*lvl).to_string()])
                    .unwrap_or_default();
                AccountModelView {
                    id: m.id,
                    name: m.label,
                    thinking_levels,
                }
            })
            .collect()
    }

    /// Builds the `agy` CLI arguments for a session under `app_data_dir` and `mode_id`.
    /// Mode `full` adds `--dangerously-skip-permissions`.
    pub fn launch_args_for(app_data_dir: &str, mode_id: Option<&str>) -> Vec<String> {
        let mut args = vec![
            "acp".into(),
            "--stdio".into(),
            "--app-data-dir".into(),
            app_data_dir.to_string(),
        ];
        if mode_id == Some(FULL_MODE_ID) {
            args.push("--dangerously-skip-permissions".into());
        }
        args
    }

    /// The agent a session runs: [`AcpProvider`] itself, launched under `app_data_dir`.
    fn agent_for(&self, app_data_dir: &str, mode_id: Option<&str>) -> AcpProvider {
        AcpProvider::for_command(
            ID,
            LABEL,
            self.bin.clone(),
            Self::launch_args_for(app_data_dir, mode_id),
            Some(model_and_effort(DEFAULT_MODEL).0.into()),
            self.registry.clone(),
            Some(STALL),
        )
    }

    /// Prepares the session environment: isolates non-host profiles from the desktop keyring via
    /// [`KEYRING_BLOCK_ENV`] (while keeping the keyring reachable for the host's own profile) and
    /// sets `HOME` for isolated test pools.
    fn prepare_config(&self, mut config: SessionConfig, account: &BoundAccount) -> SessionConfig {
        if self.pool.custom_home && !config.env.iter().any(|(k, _)| k == "HOME") {
            config
                .env
                .push(("HOME".into(), self.pool.home.display().to_string()));
        }
        for (k, v) in keyring_env_for(&account.id, &account.app_data_dir) {
            config.env.retain(|(ek, _)| ek != &k);
            config.env.push((k, v));
        }
        config
    }

    /// Verifies that the started session's profile log matches the chosen account's email.
    fn verify_started_email(&self, account: &BoundAccount, log_offset: u64) -> Result<(), String> {
        let observed = read_email_since(&self.pool.home, &account.app_data_dir, log_offset);
        verify_session_email(account.email.as_deref(), observed.as_deref())
    }
}

#[async_trait]
impl Provider for AntigravityProvider {
    fn executable_path(&self) -> Option<PathBuf> {
        Some(self.bin.clone())
    }

    fn antigravity(&self) -> Option<&AntigravityProvider> {
        Some(self)
    }

    fn info(&self) -> ProviderInfo {
        let stale = {
            let st = lock_models(&self.models);
            st.models.is_empty() || st.tried_at.is_some_and(|t| t.elapsed() > MODELS_TTL)
        };
        if stale && !self.pool.custom_home {
            kick_models(&self.models, self.bin.clone());
        }
        let allow_non_gemini = {
            let manifest = load_account_manifest(&self.pool.home);
            self.pool.effective_config(&manifest).allow_non_gemini
        };
        ProviderInfo {
            id: ID.into(),
            label: LABEL.into(),
            default_mode_id: Some(DEFAULT_MODE_ID.into()),
            modes: modes(),
            models: advertised_with(&self.models, allow_non_gemini),
            capabilities: Capabilities {
                supports_streaming: true,
                supports_session_persistence: true,
                supports_session_listing: Some(false),
                supports_dynamic_modes: true,
                supports_mcp_servers: true,
                supports_reasoning_stream: true,
                supports_tool_invocations: true,
                supports_rewind_conversation: false,
                supports_rewind_files: false,
                supports_rewind_both: false,
                extra: Default::default(),
            },
            echoes_user_message: false,
        }
    }

    async fn create_session(
        &self,
        config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        self.pool
            .check_model(config.model.as_deref())
            .map_err(ProviderError::new)?;
        let account = self
            .pool
            .pick_and_reserve(config.account.as_deref(), &config.exclude_accounts)
            .map_err(|e| ProviderError::new(e.to_string()))?;
        let turn_active = Arc::new(AtomicBool::new(true));
        let wrapped_events = wrap_events(
            events,
            self.pool.clone(),
            self.bin.clone(),
            account.id.clone(),
            turn_active.clone(),
        );
        let has_prompt = config.has_initial_prompt;
        let log_offset = log_len(&self.pool.home, &account.app_data_dir);
        let agent = self.agent_for(&account.app_data_dir, config.mode_id.as_deref());
        let inner = match agent
            .create_session(
                self.prepare_config(for_agent(config), &account),
                wrapped_events,
            )
            .await
        {
            Ok(s) => s,
            Err(e) => {
                if turn_active.swap(false, Ordering::SeqCst) {
                    self.pool.release_running(&account.id);
                }
                return Err(e);
            }
        };
        if let Err(reason) = self.verify_started_email(&account, log_offset) {
            inner.close().await;
            if turn_active.swap(false, Ordering::SeqCst) {
                self.pool.release_running(&account.id);
            }
            return Err(ProviderError::new(reason));
        }
        self.pool.record_last_used(&account.id, self.pool.now());
        if !has_prompt && turn_active.swap(false, Ordering::SeqCst) {
            self.pool.release_running(&account.id);
        }
        Ok(Arc::new(AntigravitySession::new(
            inner,
            account,
            self.pool.clone(),
            turn_active,
        )))
    }

    async fn resume_session(
        &self,
        handle: &PersistenceHandle,
        config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        let account = self.pool.resolve_for_resume(handle)?;
        self.pool.acquire_running(&account.id);
        let turn_active = Arc::new(AtomicBool::new(true));
        let wrapped_events = wrap_events(
            events,
            self.pool.clone(),
            self.bin.clone(),
            account.id.clone(),
            turn_active.clone(),
        );
        let has_prompt = config.has_initial_prompt;
        let log_offset = log_len(&self.pool.home, &account.app_data_dir);
        let agent = self.agent_for(&account.app_data_dir, config.mode_id.as_deref());
        let inner = match agent
            .resume_session(
                handle,
                self.prepare_config(for_agent(config), &account),
                wrapped_events,
            )
            .await
        {
            Ok(s) => s,
            Err(e) => {
                if turn_active.swap(false, Ordering::SeqCst) {
                    self.pool.release_running(&account.id);
                }
                return Err(e);
            }
        };
        if let Err(reason) = self.verify_started_email(&account, log_offset) {
            inner.close().await;
            if turn_active.swap(false, Ordering::SeqCst) {
                self.pool.release_running(&account.id);
            }
            return Err(ProviderError::new(reason));
        }
        if !has_prompt && turn_active.swap(false, Ordering::SeqCst) {
            self.pool.release_running(&account.id);
        }
        Ok(Arc::new(AntigravitySession::new(
            inner,
            account,
            self.pool.clone(),
            turn_active,
        )))
    }
}

/// The modes a run may ask for. An ACP agent reports its own at `session/new`; these are what the
/// picker offers before a session exists, under the names `agy` answers to, plus `full` ("Full
/// access", backed by `--dangerously-skip-permissions` and marked `dangerous` so non-owner callers
/// cannot choose or inherit it).
pub fn modes() -> Vec<AgentMode> {
    let mode = |id: &str, label: &str, tier: Option<&str>, desc: Option<&str>| AgentMode {
        id: id.into(),
        label: label.into(),
        description: desc.map(str::to_string),
        icon: None,
        color_tier: tier.map(str::to_string),
    };
    vec![
        mode(DEFAULT_MODE_ID, "Default", Some("safe"), None),
        mode("accept-edits", "Accept edits", Some("moderate"), None),
        mode("auto", "Auto", Some("moderate"), None),
        mode("plan", "Plan", Some("safe"), None),
        mode(
            FULL_MODE_ID,
            "Full access",
            Some("dangerous"),
            Some("Auto-approve all tool calls without asking (--dangerously-skip-permissions)"),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A signed-in profile, with the address its log states. The token's contents are a fake: only
    /// its existence is ever read, and the tests below say so.
    fn write_profile(home: &Path, app_data_dir: &str, email: Option<&str>) {
        let dir = home.join(GEMINI_DIR).join(app_data_dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(TOKEN_FILE), b"NOT-A-REAL-TOKEN\n").unwrap();
        if let Some(email) = email {
            std::fs::write(
                dir.join(LOG_FILE),
                format!("starting agy\napplyAuthResult: email={email}, authMethod=consumer\n"),
            )
            .unwrap();
        }
    }

    fn entry(id: &str, app_data_dir: &str, label: &str) -> AccountEntry {
        AccountEntry {
            id: id.into(),
            label: label.into(),
            email: None,
            app_data_dir: app_data_dir.into(),
            signed_in: false,
            active: false,
            is_default: false,
            added_at: None,
        }
    }

    fn write_manifest(home: &Path, active_id: Option<&str>, accounts: &[AccountEntry]) {
        let manifest = Manifest {
            active_id: active_id.map(str::to_string),
            accounts: accounts.to_vec(),
        };
        std::fs::create_dir_all(manifest_path(home).parent().expect("a manifest path")).unwrap();
        std::fs::write(
            manifest_path(home),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn a_google_sign_in_link_is_taken_and_anything_else_is_not() {
        let ok =
            "https://accounts.google.com/o/oauth2/auth?client_id=antigravity-cli&redirect_uri=\
                  https%3A%2F%2Faccounts.google.com%2F&response_type=code&scope=email&state=9f3a&\
                  code_challenge=abcDEF123&code_challenge_method=S256";
        let got = extract_google_oauth_url(&format!("open {ok} in a browser\n"));
        assert_eq!(got.as_deref(), Some(ok));
        // A PKCE authorization request is what the owner opens: `response_type=code` and
        // `code_challenge` are not credentials, so the link is never dropped for carrying one.
        assert!(!carries_secret(ok));
        assert!(carries_secret(
            "https://accounts.google.com/o/oauth2/auth?access_token=NOTAREALTOKEN-0"
        ));

        for bad in [
            "https://accounts.google.evil.test/o/oauth2/auth?response_type=code",
            "https://evil.test/o/oauth2/auth?response_type=code",
            "http://accounts.google.com/o/oauth2/auth?response_type=code",
            "https://user@accounts.google.com/o/oauth2/auth",
            "https://accounts.google.com/o/oauth2/auth?access_token=NOTAREALTOKEN-1",
            "https://accounts.google.com/o/oauth2/auth?client_secret=NOTAREALTOKEN-2",
            "https://accounts.google.com/o/oauth2/auth?refresh_token=NOTAREALTOKEN-3",
        ] {
            assert_eq!(
                extract_google_oauth_url(bad),
                None,
                "{bad} is not a sign-in link to show"
            );
        }
        // The CLI's own notice and a link to documentation are not the sign-in.
        assert_eq!(
            extract_google_oauth_url("Fetching models for the signed-in account\n"),
            None
        );
        assert_eq!(
            extract_google_oauth_url("see https://ai.google.dev/gemini-api/docs"),
            None
        );
    }

    #[test]
    fn a_sign_in_link_over_the_cap_is_not_shown() {
        let tail = "x".repeat(URL_MAX);
        let text =
            format!("open https://accounts.google.com/o/oauth2/auth?state={tail} and sign in\n");
        assert_eq!(extract_google_oauth_url(&text), None);
    }

    #[test]
    fn the_signed_in_address_is_the_last_one_the_log_states() {
        let text = "applyAuthResult: email=first@example.com, authMethod=consumer\n\
                    something else\n\
                    applyAuthResult: email=alice@example.com, authMethod=consumer\n";
        assert_eq!(
            extract_email_from_log(text),
            Some("alice@example.com".to_string())
        );
        assert_eq!(extract_email_from_log("nothing about an account\n"), None);
        // A value that is not an address is never carried back.
        assert_eq!(
            extract_email_from_log("applyAuthResult: email=NOTAREALTOKEN-8f3a9c2e\n"),
            None
        );
        assert_eq!(
            extract_email_from_log("applyAuthResult: email=two words@example.com\n"),
            None,
            "a value with whitespace in it is not carried back"
        );
    }

    #[test]
    fn the_models_of_the_cli_are_read_out() {
        let out = "Fetching models for owner@example.com\n\
                   gemini-4-neon-high\tGemini Neon (High)\n\
                   gemini-helium-high\tGemini Helium (High)\n\
                   \n";
        let models = parse_agy_models_output(out);
        assert_eq!(models.len(), 2);
        assert_eq!(models[1].id, "gemini-helium-high");
        assert_eq!(models[1].label, "Gemini Helium (High)");
        assert!(
            models[1].is_default,
            "the default model is the one a run gets"
        );
        assert!(!models[0].is_default);
        assert!(parse_agy_models_output("no tab here\n").is_empty());
        assert!(parse_agy_models_output("").is_empty());
    }

    #[test]
    fn a_listed_id_reaches_the_agent_as_model_and_effort() {
        let asked = |model: Option<&str>, effort: Option<&str>| {
            let config = SessionConfig {
                model: model.map(Into::into),
                thinking_option_id: effort.map(Into::into),
                ..Default::default()
            };
            let got = for_agent(config);
            (got.model.unwrap(), got.thinking_option_id)
        };
        let want =
            |model: &str, effort: Option<&str>| (model.to_string(), effort.map(String::from));
        assert_eq!(asked(None, None), want("gemini-helium", Some("high")));
        assert_eq!(
            asked(Some(" "), Some("low")),
            want("gemini-helium", Some("low"))
        );
        let neon = want("gemini-4-neon", Some("xhigh"));
        assert_eq!(asked(Some("gemini-4-neon-xhigh"), None), neon);
        let chosen = want("gemini-4-neon", Some("low"));
        assert_eq!(asked(Some("gemini-4-neon-high"), Some("low")), chosen);
        let apart = want("gemini-pro-orchestrator", None);
        assert_eq!(asked(Some("gemini-pro-orchestrator"), None), apart);
    }

    #[test]
    fn the_first_model_stands_when_the_cli_lists_another_default() {
        let models = parse_agy_models_output("gemini-4-neon-low\tGemini 4 Neon Low\n");
        assert_eq!(models.len(), 1);
        assert!(models[0].is_default);
    }

    #[test]
    fn the_default_model_is_advertised_even_when_the_cli_does_not_list_it() {
        let models = Arc::new(Mutex::new(ModelCacheState::default()));
        let shown = advertised(&models);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].id, DEFAULT_MODEL);
        assert!(shown[0].is_default);
    }

    #[test]
    fn a_profile_directory_has_to_be_one_agy_would_take() {
        assert!(valid_app_data_dir(DEFAULT_APP_DATA_DIR));
        assert!(valid_app_data_dir("antigravity-cli-acct-1a2b3c4d"));
        assert!(valid_app_data_dir("antigravity-cli-acct-a"));
        assert!(!valid_app_data_dir("antigravity-cli-acct-"));
        assert!(!valid_app_data_dir("antigravity-cli-acct-_1a2b3c4d"));
        let too_long = format!("antigravity-cli-acct-{}", "a".repeat(33));
        assert!(!valid_app_data_dir(&too_long));
        assert!(valid_app_data_dir("antigravity-cli-acct-1a2b3c4d5e6f"));
        assert!(!valid_app_data_dir("/home/nez/.gemini/antigravity-cli"));
        assert!(!valid_app_data_dir("../antigravity-cli"));
        assert!(!valid_app_data_dir("antigravity-cli-acct-../../etc"));
        assert!(!valid_app_data_dir("antigravity"));
        assert!(safe_id(DEFAULT_ACCOUNT_ID));
        assert!(safe_id("acct-1a2b3c4d"));
        assert!(!safe_id(""));
        assert!(!safe_id(".."));
        assert!(!safe_id("a b"));
        assert!(!safe_id("Account"));
    }

    #[test]
    fn accounts_are_discovered_switched_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        let empty = list_accounts_at(home, false).unwrap();
        assert!(empty.accounts.is_empty());
        assert!(!empty.installed);
        assert_eq!(empty.active_id.as_deref(), Some(DEFAULT_ACCOUNT_ID));

        // The host's own profile, signed in, with the address its log states.
        write_profile(home, DEFAULT_APP_DATA_DIR, Some("owner@example.com"));
        let one = list_accounts_at(home, true).unwrap();
        assert_eq!(one.accounts.len(), 1);
        assert_eq!(one.accounts[0].id, DEFAULT_ACCOUNT_ID);
        assert!(one.accounts[0].signed_in && one.accounts[0].is_default);
        assert_eq!(one.accounts[0].email.as_deref(), Some("owner@example.com"));
        assert_eq!(
            one.accounts[0].label, "owner@example.com",
            "the address replaces the label the profile was given"
        );
        assert_eq!(one.active_id.as_deref(), Some(DEFAULT_ACCOUNT_ID));
        assert!(one.accounts[0].active);
        assert_eq!(active_app_data_dir_at(home), DEFAULT_APP_DATA_DIR);
        let json = serde_json::to_string(&one).unwrap();
        assert!(!json.contains("NOT-A-REAL-TOKEN"), "{json}");

        // A second account, signed in and listed.
        let second = entry("acct-1a2b3c4d", "antigravity-cli-acct-1a2b3c4d", "Work");
        write_manifest(home, None, std::slice::from_ref(&second));
        write_profile(home, &second.app_data_dir, Some("work@example.com"));
        let two = list_accounts_at(home, true).unwrap();
        assert_eq!(two.accounts.len(), 2);
        assert_eq!(two.active_id.as_deref(), Some(DEFAULT_ACCOUNT_ID));
        assert_eq!(two.accounts[0].id, DEFAULT_ACCOUNT_ID);

        let switched = switch_account_at(home, "acct-1a2b3c4d").unwrap();
        assert_eq!(switched.active_id.as_deref(), Some("acct-1a2b3c4d"));
        assert_eq!(
            switched
                .accounts
                .iter()
                .find(|e| e.id == "acct-1a2b3c4d")
                .map(|e| e.active),
            Some(true)
        );
        assert_eq!(
            active_app_data_dir_at(home),
            "antigravity-cli-acct-1a2b3c4d",
            "a run gets the active account's profile"
        );
        assert_eq!(
            load_manifest(home).active_id.as_deref(),
            Some("acct-1a2b3c4d"),
            "the switch is kept"
        );

        // An account with no sign-in on this host is not switched to.
        let unsigned = entry(
            "acct-00000000",
            "antigravity-cli-acct-00000000",
            "Not signed in",
        );
        write_manifest(
            home,
            Some("acct-1a2b3c4d"),
            &[second.clone(), unsigned.clone()],
        );
        let refused = switch_account_at(home, "acct-00000000");
        assert!(
            matches!(refused, Err(AccountError::BadRequest(_))),
            "{refused:?}"
        );
        assert!(list_accounts_at(home, true)
            .unwrap()
            .accounts
            .iter()
            .any(|e| e.id == "acct-00000000" && !e.signed_in));
        // The host's own profile is never removed here, whatever else is on this host.
        let kept = remove_account_at(home, DEFAULT_ACCOUNT_ID);
        assert!(matches!(kept, Err(AccountError::BadRequest(_))), "{kept:?}");
        assert!(token_path(home, DEFAULT_APP_DATA_DIR).exists());

        // An unknown account is a 404, and an empty id a 400.
        assert!(matches!(
            switch_account_at(home, "acct-nosuch"),
            Err(AccountError::NotFound(_))
        ));
        assert!(matches!(
            remove_account_at(home, "  "),
            Err(AccountError::BadRequest(_))
        ));

        // The isolated account goes, its directory with it, and the active one falls back.
        let after = remove_account_at(home, "acct-1a2b3c4d").unwrap();
        assert!(!home
            .join(GEMINI_DIR)
            .join("antigravity-cli-acct-1a2b3c4d")
            .exists());
        assert_eq!(after.accounts.len(), 2);
        assert!(!after.accounts.iter().any(|e| e.id == "acct-1a2b3c4d"));
        assert_eq!(after.active_id.as_deref(), Some(DEFAULT_ACCOUNT_ID));

        // A manifest that cannot be read says nothing: the host's own profile, whose sign-in is on
        // disk, is still listed.
        std::fs::write(manifest_path(home), "not json at all").unwrap();
        let still = list_accounts_at(home, true).unwrap();
        assert_eq!(still.accounts.len(), 1);
        assert_eq!(still.accounts[0].id, DEFAULT_ACCOUNT_ID);
        assert_eq!(still.active_id.as_deref(), Some(DEFAULT_ACCOUNT_ID));
    }

    #[test]
    fn a_profile_the_manifest_does_not_list_is_still_discovered() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        write_profile(home, DEFAULT_APP_DATA_DIR, None);
        let listing = list_accounts_at(home, false).unwrap();
        assert_eq!(listing.accounts.len(), 1);
        assert_eq!(listing.accounts[0].label, DEFAULT_LABEL);
        assert_eq!(listing.accounts[0].email, None);
        assert!(listing.accounts[0].signed_in);
        // Removing it is refused, and its directory is left alone.
        let refused = remove_account_at(home, DEFAULT_ACCOUNT_ID);
        assert!(matches!(refused, Err(AccountError::BadRequest(_))));
        assert!(token_path(home, DEFAULT_APP_DATA_DIR).exists());
    }

    #[test]
    fn an_account_that_is_not_the_host_profile_is_never_removed_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        write_profile(home, DEFAULT_APP_DATA_DIR, Some("owner@example.com"));
        // An account named after the host's profile directory: it is not an isolated one, so its
        // removal is refused rather than taking the host's sign-in away with it.
        let same_dir = entry(
            "clone",
            "antigravity-cli",
            "A second name for the host profile",
        );
        write_manifest(home, None, &[same_dir]);
        let listing = list_accounts_at(home, true).unwrap();
        assert_eq!(listing.accounts.len(), 2);
        let refused = remove_account_at(home, "clone");
        assert!(
            matches!(refused, Err(AccountError::BadRequest(_))),
            "{refused:?}"
        );
        assert!(token_path(home, DEFAULT_APP_DATA_DIR).exists());
        assert!(home.join(GEMINI_DIR).join("antigravity-cli").is_dir());
    }

    #[test]
    fn an_entry_that_is_not_safe_is_never_listed_or_run() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        write_profile(home, DEFAULT_APP_DATA_DIR, Some("owner@example.com"));
        let unsafe_dir = entry(
            "acct-ok12345",
            "/etc/antigravity-cli",
            "an absolute directory",
        );
        let unsafe_id = entry(
            "../escape",
            "antigravity-cli-acct-1a2b3c4d",
            "an id that is a path",
        );
        write_manifest(home, None, &[unsafe_dir, unsafe_id]);
        let listing = list_accounts_at(home, true).unwrap();
        assert_eq!(
            listing.accounts.len(),
            1,
            "only the host's own profile is listed: {:#?}",
            listing.accounts
        );
        assert_eq!(
            active_app_data_dir_at(home),
            DEFAULT_APP_DATA_DIR,
            "a run never gets a directory the manifest tried to name"
        );
    }

    #[test]
    fn a_label_is_cleaned_and_capped() {
        assert_eq!(label_of(Some("  Work  "), "fallback"), "Work");
        assert_eq!(label_of(Some(""), "fallback"), "fallback");
        assert_eq!(label_of(None, "fallback"), "fallback");
        let long = label_of(Some(&"x".repeat(200)), "fallback");
        assert_eq!(long.len(), LABEL_MAX);
        assert_eq!(
            label_of(Some("a\u{7}b"), "fallback"),
            "ab",
            "a control character is not carried into a label"
        );
    }
}
