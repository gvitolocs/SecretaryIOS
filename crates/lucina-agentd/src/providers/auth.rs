//! The owner's bring-your-own-subscription providers: what is installed on this host, whether it
//! is signed in, and how to start a login. Served by `GET /providers/{id}/auth` and
//! `POST /providers/{id}/auth/login` ([`crate::api::catalog`]).
//!
//! It covers `claude`, `codex`, `zcode`, `qoder`, `grokbuild` and `antigravity`. Qoder (`qodercli`)
//! and GrokBuild (`gbot`, Grok Bot) are discovered and signed in from here and are not session
//! providers yet: agentd runs no agent on either until one speaks a transport end to end, which is a
//! provider change with its own tests ([`crate::providers`]). Antigravity (`agy`) *is* a session
//! provider ([`crate::providers::antigravity`]): this layer reports only whether the host's own
//! profile has a session, and its multi-account sign-in, switching and listing are its own routes.
//!
//! **The redaction rule.** Nothing in this module reads, returns or logs a credential:
//!
//! - a sign-in is a file's *existence*, or one boolean field of the provider's own status file;
//! - an account is read only from a file whose name says nothing about credentials
//!   ([`SECRET_NAMES`]), only under a name key ([`ACCOUNT_KEYS`]), and only when the value reads
//!   like a person's address or display name ([`is_account`], which refuses anything token-shaped);
//! - an environment variable is reported by *name*, never by value;
//! - a login command's output is never passed on. Only the verification link and the device code
//!   are parsed out of it ([`parse_login_output`]), and a link that carries a credential in its
//!   query or fragment is dropped rather than shown ([`SECRET_QUERY_KEYS`], [`carries_secret`]).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::process::{resolve_program, signal_tree, start_ticks};

/// How one BYOS provider looks from this host (`GET /providers/{id}/auth`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatus {
    pub provider: String,
    /// The provider's own CLI (or, for ZCode, its bundle) is here.
    pub installed: bool,
    /// Something on this host says the provider has a session.
    pub signed_in: bool,
    /// The account the provider's own config states: an address or a display name, never a key.
    pub account: Option<String>,
    /// `oauth`, `cli`, `app`, `api-key` or `none`.
    pub method: String,
    pub detail: Option<String>,
}

/// What the owner has to do to sign a provider in (`POST /providers/{id}/auth/login`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginStart {
    pub provider: String,
    /// `device-code`, `url`, `cli`, `manual` or `missing`.
    pub method: String,
    pub auth_url: Option<String>,
    pub user_code: Option<String>,
    pub instructions: String,
}

/// One provider this layer answers for. Every path is relative to the owner's home.
struct Byos {
    id: &'static str,
    label: &'static str,
    /// Program names, in the order they are looked for (`~/` is expanded).
    bins: &'static [&'static str],
    /// Paths whose existence also means the CLI is here, for a provider that is not a program
    /// on `PATH`.
    paths: &'static [&'static str],
    /// Paths whose existence means a session, each with the method it implies.
    markers: &'static [(&'static str, &'static str)],
    /// JSON files whose boolean key says the same (`signedIn`).
    flags: &'static [(&'static str, &'static str)],
    /// JSON files an account name may be read from.
    accounts: &'static [&'static str],
    /// Environment names whose presence means a key-based sign-in. Names only, values never.
    keys: &'static [&'static str],
    /// The CLI's login arguments; empty when nothing can be started from here.
    login: &'static [&'static str],
    guidance: &'static str,
}

const BYOS: &[Byos] = &[
    Byos {
        id: "claude",
        label: "Claude Code",
        bins: &["claude", "~/.local/bin/claude"],
        paths: &[],
        markers: &[
            (".claude.json", "oauth"),
            (".claude/.credentials.json", "oauth"),
        ],
        flags: &[],
        accounts: &[".claude.json"],
        keys: &["ANTHROPIC_API_KEY"],
        login: &["auth", "login"],
        guidance: "run `claude auth login` on this host: it prints a Claude link to open in a \
                   browser. `claude setup-token` makes a long-lived key instead, which the owner \
                   pastes into the lane config themselves.",
    },
    Byos {
        id: "codex",
        label: "Codex",
        bins: &["codex", "~/.local/bin/codex"],
        paths: &[],
        // `auth.json` holds the account's tokens: it is only ever stat'ed.
        markers: &[
            (".codex/auth.json", "oauth"),
            (".codex/tokens.json", "oauth"),
        ],
        flags: &[],
        accounts: &[],
        keys: &["OPENAI_API_KEY"],
        login: &["login", "--device-auth"],
        guidance: "run `codex login --device-auth` on this host: it prints a link and a short \
                   code to enter at it.",
    },
    Byos {
        id: "zcode",
        label: "ZCode",
        bins: &["zcode"],
        paths: &["opt/zcode-appimage/resources/glm/zcode.cjs"],
        markers: &[(".zcode", "cli")],
        flags: &[],
        accounts: &[],
        keys: &[],
        login: &[],
        guidance: "ZCode signs in through its own app or CLI on this host: its session is the \
                   `~/.zcode` directory, and agentd runs the bundle with `node zcode.cjs`.",
    },
    Byos {
        id: "qoder",
        label: "Qoder",
        bins: &["qodercli", "~/.local/bin/qodercli"],
        paths: &[],
        markers: &[
            (".qoder/credentials.json", "oauth"),
            (".qoder/auth.json", "oauth"),
            (".qoder", "cli"),
        ],
        flags: &[],
        accounts: &[".qoder/config.json", ".qoder/settings.json"],
        keys: &[],
        login: &["auth", "login"],
        guidance: "run `qodercli auth login` on this host (some builds say `qodercli login`): it \
                   prints the Qoder link to open. The `qoder` lane reads the same `~/.qoder` \
                   session.",
    },
    Byos {
        id: "grokbuild",
        label: "GrokBuild",
        bins: &["gbot", "~/.local/bin/gbot", "grok-bot"],
        paths: &[],
        markers: &[
            (".grokbot", "cli"),
            (".config/Grok Bot/gateway-descriptor.json", "app"),
        ],
        flags: &[(".config/Grok Bot/desktop-status.json", "signedIn")],
        accounts: &[
            ".config/Grok Bot/desktop-status.json",
            ".grokbot/config.json",
        ],
        keys: &["CURSOR_ACCESS_TOKEN"],
        login: &[],
        guidance: "GrokBuild signs in through the Grok Bot app on this host, or through \
                   `CURSOR_ACCESS_TOKEN` for `gbot`; neither login is started from here.",
    },
    Byos {
        id: "antigravity",
        label: "Antigravity CLI",
        bins: &["agy", "~/.local/bin/agy"],
        paths: &[],
        // `antigravity-oauth-token` holds the account's token: it is only ever stat'ed. Its contents
        // are never read, and the account's own sign-in state is per profile directory, which
        // `GET /providers/antigravity/accounts` ([`crate::providers::antigravity`]) lists.
        markers: &[(".gemini/antigravity-cli/antigravity-oauth-token", "oauth")],
        flags: &[],
        accounts: &[],
        keys: &[],
        login: &[],
        guidance: "Antigravity signs in one Google account at a time, each under its own profile \
                   directory: `POST /providers/antigravity/accounts/login` starts a sign-in and \
                   answers with the Google link, \
                   `POST /providers/antigravity/accounts/login/{loginId}/complete` finishes it with \
                   the authorization code or callback URL, \
                   `POST /providers/antigravity/accounts/switch` makes an account the active one, \
                   `DELETE /providers/antigravity/accounts/{accountId}` removes one and \
                   `GET /providers/antigravity/accounts` lists them all.",
    },
];

/// The provider ids this layer answers for.
pub fn provider_ids() -> Vec<&'static str> {
    BYOS.iter().map(|p| p.id).collect()
}

fn probe(id: &str) -> Option<&'static Byos> {
    BYOS.iter().find(|p| p.id == id)
}

/// The keys an account name may be read from, at any depth in the file.
const ACCOUNT_KEYS: &[&str] = &[
    "email",
    "emailAddress",
    "email_address",
    "account",
    "accountName",
    "userName",
    "username",
    "login",
    "handle",
    "nickname",
    "displayName",
];

/// A file whose own name says it holds credentials is never opened: its existence is the answer.
const SECRET_NAMES: &[&str] = &[
    "token",
    "secret",
    "credential",
    "password",
    "passwd",
    "cookie",
    "auth",
    "key",
    "session",
    ".env",
];

/// A query or fragment key naming a credential, so that the link holding it is not shown. A
/// device-flow link carries `user_code`, which is meant to be typed; an authorization code is not.
const SECRET_QUERY_KEYS: &[&str] = &[
    "code",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "api_key",
    "apikey",
    "x-api-key",
    "key",
    "secret",
    "client_secret",
    "password",
    "passwd",
    "private_key",
    "cookie",
    "bearer",
    "auth",
    "jwt",
    "ticket",
    "sig",
    "signature",
    "session",
];

/// The links that say where to sign in, over a documentation page the CLI also prints.
const SIGN_IN_HINTS: &[&str] = &[
    "auth", "login", "signin", "sign-in", "oauth", "device", "activate", "verify", "sso", "account",
];

/// The longest account string kept.
const ACCOUNT_MAX: usize = 96;
/// How deep a config file is searched for an account or a flag.
const ACCOUNT_DEPTH: usize = 8;
/// The longest unbroken run an account may hold: below a key, a JWT or a base64 blob.
const ACCOUNT_RUN: usize = 20;
/// How long a name's local part may be.
const WHO_MAX: usize = 64;
/// The largest config file read for an account or a flag.
const CONFIG_MAX_BYTES: u64 = 1 << 20;
/// The longest link accepted.
const URL_MAX: usize = 512;
/// The longest run of code bytes a device code may be.
const CODE_MAX: usize = 32;
/// What a link may end with in a terminal's output, none of it part of the link.
const URL_TRIM: &str = "..,;:!?'\"`)].}";
/// What cannot be part of a link at all: quotes, brackets, and the punctuation that follows one.
const URL_STOP: &[u8] = b"\"'`<>()[],;\\|";

/// How long [`start_login`] waits for the CLI to print its link or code.
const CAPTURE: Duration = Duration::from_secs(15);
/// How long a login process may live once it is started: it waits for the browser.
const LOGIN_LIFE: Duration = Duration::from_secs(600);
/// How often the captured output is looked at while waiting.
const POLL: Duration = Duration::from_millis(200);
/// How long the output pipes get to flush after the process is gone.
const SETTLE: Duration = Duration::from_millis(50);
/// The most of a login command's output kept while looking for the link.
const OUTPUT_CAP: usize = 64 * 1024;

/// The sign-in state of one BYOS provider on this host: read-only, and free of secrets by the rule
/// at the top of this module. `None` for a provider this layer does not know.
pub fn check_auth(provider_id: &str) -> Option<AuthStatus> {
    check_auth_at(
        provider_id,
        &home_dir(),
        |name| resolve_program(name).is_some(),
        |key| std::env::var_os(key).is_some_and(|v| !v.is_empty()),
    )
}

/// [`check_auth`], from a home directory and two probes, so that tests never read the real `HOME`,
/// `PATH` or environment.
pub fn check_auth_at(
    provider_id: &str,
    home: &Path,
    has_bin: impl Fn(&str) -> bool,
    has_key: impl Fn(&str) -> bool,
) -> Option<AuthStatus> {
    let p = probe(provider_id)?;
    let at = |rel: &str| !home.as_os_str().is_empty() && home.join(rel).exists();
    let installed = p.bins.iter().copied().any(has_bin) || p.paths.iter().copied().any(at);
    let marker = p.markers.iter().copied().find(|&(rel, _)| at(rel));
    let flag = p
        .flags
        .iter()
        .copied()
        .find(|&(f, key)| at(f) && flag_set(&home.join(f), key));
    let key = p.keys.iter().copied().find(|&k| has_key(k));
    let signed_in = marker.is_some() || flag.is_some() || key.is_some();
    let method = match (marker, flag, key) {
        (Some((_, m)), _, _) => m,
        (None, Some(_), _) => "app",
        (None, None, Some(_)) => "api-key",
        (None, None, None) => "none",
    };
    let account = if signed_in {
        p.accounts
            .iter()
            .copied()
            .find_map(|rel| account_of(&home.join(rel)))
    } else {
        None
    };
    let detail = if signed_in {
        let found = match (marker, flag, key) {
            (Some((rel, _)), _, _) => format!("session in ~/{rel}"),
            (None, Some((file, _)), _) => format!("~/{file} reports a sign-in"),
            (None, None, Some(name)) => {
                format!("{name} is set in the daemon's environment; its value is never read")
            }
            (None, None, None) => "a session is present".to_string(),
        };
        Some(if installed {
            found
        } else {
            format!("{found}, but the CLI is not installed on this host")
        })
    } else if installed {
        let marks = list(p.markers.iter().map(|(rel, _)| format!("~/{rel}")));
        Some(format!(
            "nothing at {marks}, so it has no session here: POST /providers/{}/auth/login starts \
             one",
            p.id
        ))
    } else {
        let looked_for: Vec<String> = p
            .bins
            .iter()
            .map(|b| b.to_string())
            .chain(p.paths.iter().map(|r| format!("~/{r}")))
            .collect();
        Some(format!(
            "{} is not installed here (looking for {})",
            p.label,
            list(looked_for)
        ))
    };
    Some(AuthStatus {
        provider: p.id.to_string(),
        installed,
        signed_in,
        account,
        method: method.to_string(),
        detail,
    })
}

/// Starts a provider's own login command and answers with what the owner does with it.
pub async fn start_login(provider_id: &str) -> Option<LoginStart> {
    let p = probe(provider_id)?;
    if p.login.is_empty() {
        return Some(LoginStart {
            provider: p.id.to_string(),
            method: "manual".to_string(),
            auth_url: None,
            user_code: None,
            instructions: p.guidance.to_string(),
        });
    }
    let Some(bin) = p.bins.iter().copied().find_map(resolve_program) else {
        let names = list(p.bins.iter().map(|b| b.to_string()));
        return Some(LoginStart {
            provider: p.id.to_string(),
            method: "missing".to_string(),
            auth_url: None,
            user_code: None,
            instructions: format!(
                "{} is not installed on this host (looking for {}). {}",
                p.label, names, p.guidance
            ),
        });
    };
    let text = login_output(&bin, p.login).await;
    let mut out = parse_login_output(p.id, &text);
    if out.auth_url.is_none() && out.user_code.is_none() {
        out.instructions = format!(
            "`{} {}` printed no link within {} s; it may still be waiting on this host. {}",
            bin.display(),
            p.login.join(" "),
            CAPTURE.as_secs(),
            p.guidance
        );
    }
    Some(out)
}

/// Runs the CLI's own login command and answers with the output seen while waiting for a link. Its
/// caller never passes this text on: it is only ever read through [`parse_login_output`].
///
/// The process outlives the answer on purpose: a sign-in waits for the browser, so ending it when
/// the link appears is what would stop the login from ever landing. [`LOGIN_LIFE`] is the cap, and
/// the process group is its own, so [`signal_tree`] can end the whole of it.
async fn login_output(bin: &Path, args: &[&str]) -> String {
    let mut child = match tokio::process::Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .envs(crate::env::scrubbed_env(&[]))
        .process_group(0)
        .kill_on_drop(false)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "the provider login command would not start");
            return String::new();
        }
    };
    let pid = child.id().unwrap_or_default();
    let ticks = start_ticks(pid);
    let seen = Arc::new(Mutex::new(String::new()));
    if let Some(out) = child.stdout.take() {
        copy_output(out, seen.clone());
    }
    if let Some(err) = child.stderr.take() {
        copy_output(err, seen.clone());
    }
    let done = Arc::new(AtomicBool::new(false));
    let waited = done.clone();
    tokio::spawn(async move {
        let went_long = tokio::time::timeout(LOGIN_LIFE, child.wait()).await;
        if went_long.is_err() {
            if let Some(t) = ticks {
                signal_tree(pid, t, rustix::process::Signal::KILL);
            }
        }
        waited.store(true, Ordering::SeqCst);
    });
    let until = tokio::time::Instant::now() + CAPTURE;
    loop {
        let text = snapshot(&seen);
        if parse_ready(&text) {
            return text;
        }
        if done.load(Ordering::SeqCst) || tokio::time::Instant::now() >= until {
            tokio::time::sleep(SETTLE).await;
            return snapshot(&seen);
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Copies one pipe of the login process into `into`, up to [`OUTPUT_CAP`], until it closes.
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
    let text = seen.lock().unwrap_or_else(|p| p.into_inner());
    text.clone()
}

fn parse_ready(text: &str) -> bool {
    device_code(text).is_some() || auth_url(text).is_some()
}

/// The link and the device code out of a login command's output, and nothing else of it: that
/// output can hold a credential, so it never reaches a response.
pub fn parse_login_output(provider_id: &str, text: &str) -> LoginStart {
    let user_code = device_code(text);
    let auth_url = auth_url(text);
    let method = if auth_url.is_some() && user_code.is_some() {
        "device-code"
    } else if auth_url.is_some() {
        "url"
    } else {
        "cli"
    };
    let guide = match probe(provider_id) {
        Some(p) => p.guidance.to_string(),
        None => format!(
            "run the provider's own login command on this host, then check \
             GET /providers/{provider_id}/auth again."
        ),
    };
    let instructions = match (&auth_url, &user_code) {
        (Some(u), Some(c)) => format!(
            "open {u} on any device and enter the code {c}, then check \
             GET /providers/{provider_id}/auth again."
        ),
        (Some(u), None) => format!(
            "open {u} in a browser and finish the sign-in, then check \
             GET /providers/{provider_id}/auth again."
        ),
        (None, Some(c)) => {
            format!("the output holds the code {c} but no link to use it with. {guide}")
        }
        (None, None) => guide,
    };
    LoginStart {
        provider: provider_id.to_string(),
        method: method.to_string(),
        auth_url,
        user_code,
        instructions,
    }
}

/// Every `https://` link in `text`, in the order they appear, each cut at the first character that
/// cannot be part of a link, and dropped when the owner could not use it or when it carries a
/// credential.
fn urls(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(start) = find_from(bytes, b"https://", from) {
        let mut end = start + "https://".len();
        while end < bytes.len() && is_url_byte(bytes[end]) {
            end += 1;
        }
        from = end;
        let cut = trim_url(&text[start..end]);
        if dead_link(cut) || carries_secret(cut) {
            continue;
        }
        out.push(cut.to_string());
    }
    out
}

/// The link to open: one that says where to sign in, or the first link when none of them does.
fn auth_url(text: &str) -> Option<String> {
    let all = urls(text);
    let signed = all
        .iter()
        .find(|u| says_sign_in(u.as_str()))
        .map(|u| u.to_string());
    signed.or_else(|| all.first().cloned())
}

fn says_sign_in(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    SIGN_IN_HINTS.iter().any(|h| lower.contains(*h))
}

fn find_from(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len())
        .enumerate()
        .skip(from)
        .find(|(_, w)| *w == needle)
        .map(|(i, _)| i)
}

/// What can be part of a link: printable ASCII that is not a quote, a bracket or the punctuation
/// that a terminal prints around one.
fn is_url_byte(b: u8) -> bool {
    (0x21..=0x7e).contains(&b) && !URL_STOP.contains(&b)
}

fn trim_url(raw: &str) -> &str {
    let keep = raw
        .char_indices()
        .rfind(|(_, c)| !URL_TRIM.contains(*c))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or_default();
    &raw[..keep]
}

/// A link the owner cannot use: empty, over [`URL_MAX`], with no host, `localhost`, a bare address,
/// or a `user@` in front of the host.
fn dead_link(url: &str) -> bool {
    if url.is_empty() || url.len() > URL_MAX {
        return true;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return true;
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    if authority.is_empty() || authority.contains('@') {
        return true;
    }
    let host = authority.split(':').next().unwrap_or(authority);
    let bare_address = host.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    host.is_empty() || host.eq_ignore_ascii_case("localhost") || bare_address
}

/// Whether a link's query or fragment carries a credential under one of [`SECRET_QUERY_KEYS`].
fn carries_secret(url: &str) -> bool {
    let from = url.find(['?', '#']).unwrap_or(url.len());
    url[from..]
        .split(['?', '&', '#'])
        .filter_map(|kv| kv.split_once('='))
        .any(|(k, _)| SECRET_QUERY_KEYS.contains(&k.to_ascii_lowercase().as_str()))
}

/// The code the owner types at the verification site: the first run of code bytes that stands alone
/// in the output and is shaped like a code ([`shaped_code`]). Half of a longer word is never taken,
/// because that is what the inside of a key or a JWT looks like.
fn device_code(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !is_code_byte(bytes[i]) {
            i += 1;
            continue;
        }
        let mut end = i;
        while end < bytes.len() && is_code_byte(bytes[end]) {
            end += 1;
        }
        let alone = (i == 0 || !is_word_byte(bytes[i - 1]))
            && (end == bytes.len() || !is_word_byte(bytes[end]));
        if alone {
            if let Some(code) = shaped_code(&text[i..end]) {
                return Some(code);
            }
        }
        i = end;
    }
    None
}

fn is_code_byte(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-'
}

/// What makes a run part of something larger: a letter, a digit or a dash.
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

/// Whether a run of code bytes is shaped like a device code: two or three groups of 4 to 9 upper
/// case letters and digits, with a letter somewhere in it. A date (`2026-12-15`), a UUID (four
/// groups, and over [`CODE_MAX`]), a hex key (one group) and a version (`1.2-34`) are not.
fn shaped_code(run: &str) -> Option<String> {
    if run.starts_with('-') || run.ends_with('-') || run.len() > CODE_MAX {
        return None;
    }
    let mut groups = 0usize;
    for part in run.split('-') {
        if !group_ok(part) {
            return None;
        }
        groups += 1;
    }
    // At least one letter: a run of digits alone is a date or a number, not a code.
    let lettered = run.chars().any(|c| c.is_ascii_alphabetic());
    if (2..=3).contains(&groups) && lettered {
        Some(run.to_string())
    } else {
        None
    }
}

fn group_ok(part: &str) -> bool {
    (4..=9).contains(&part.len()) && part.chars().all(is_code_char)
}

fn is_code_char(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit()
}

/// The account a provider states in its own config, if it states one in a shape that is safe to
/// return.
fn account_of(path: &Path) -> Option<String> {
    find_account(&read_json(path)?, 0)
}

/// Parses a small JSON config. A file named like a credential is never opened (the rule at the top
/// of this module), and neither is a missing, oversized or unparsable one.
fn read_json(path: &Path) -> Option<Value> {
    let leaf = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let lower = leaf.to_lowercase();
    if SECRET_NAMES.iter().any(|w| lower.contains(*w)) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > CONFIG_MAX_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn find_account(value: &Value, depth: usize) -> Option<String> {
    if depth > ACCOUNT_DEPTH {
        return None;
    }
    match value {
        Value::Object(map) => {
            for key in ACCOUNT_KEYS {
                if let Some(Value::String(v)) = map.get(*key) {
                    if is_account(v) {
                        return Some(v.trim().to_string());
                    }
                }
            }
            map.values().find_map(|v| find_account(v, depth + 1))
        }
        Value::Array(items) => items.iter().find_map(|v| find_account(v, depth + 1)),
        _ => None,
    }
}

/// Whether a provider's own status file says it is signed in. A file that cannot be read, or that
/// holds no such field, says nothing.
fn flag_set(path: &Path, key: &str) -> bool {
    read_json(path).is_some_and(|v| find_bool(&v, key, 0).unwrap_or_default())
}

fn find_bool(value: &Value, key: &str, depth: usize) -> Option<bool> {
    if depth > ACCOUNT_DEPTH {
        return None;
    }
    match value {
        Value::Object(map) => match map.get(key) {
            Some(Value::Bool(b)) => Some(*b),
            _ => map.values().find_map(|v| find_bool(v, key, depth + 1)),
        },
        Value::Array(items) => items.iter().find_map(|v| find_bool(v, key, depth + 1)),
        _ => None,
    }
}

/// Whether a config value reads like a person's address or display name rather than a credential.
/// A refusal only ever costs the `account` field, so the shape is checked strictly.
fn is_account(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() || v.chars().count() > ACCOUNT_MAX {
        return false;
    }
    if v.contains("://") || longest_run(v) >= ACCOUNT_RUN {
        return false;
    }
    if !v.chars().all(name_char) {
        return false;
    }
    if v.contains('@') {
        return looks_like_address(v);
    }
    // Without an address, only a display name: words a person is called by. A bare identifier is
    // what an opaque id or a key looks like, and it is never returned.
    v.contains(' ') && v.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || " .@_-+()".contains(c)
}

/// Exactly one `@`, a local part a mail system would accept, and a domain with a dot in it.
fn looks_like_address(v: &str) -> bool {
    let mut parts = v.split('@');
    let who = parts.next().unwrap_or_default();
    let domain = match parts.next() {
        Some(d) => d,
        None => return false,
    };
    !who.is_empty()
        && who.len() < WHO_MAX
        && parts.next().is_none()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

/// The longest unbroken run of `[A-Za-z0-9_-]`: what a key, a JWT or a base64 blob is made of, and
/// what a name or an address is not.
fn longest_run(value: &str) -> usize {
    let mut best = 0;
    let mut now = 0;
    for c in value.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            now += 1;
            best = best.max(now);
        } else {
            now = 0;
        }
    }
    best
}

fn list(items: impl IntoIterator<Item = String>) -> String {
    items.into_iter().collect::<Vec<_>>().join(", ")
}

fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_bin(_: &str) -> bool {
        false
    }

    fn all_bins(_: &str) -> bool {
        true
    }

    fn no_key(_: &str) -> bool {
        false
    }

    fn status_of(id: &str, home: &Path) -> AuthStatus {
        check_auth_at(id, home, all_bins, no_key).expect("a known provider answers")
    }

    /// A home-relative file, with its directories created (`body` is what it holds).
    fn write(home: &Path, rel: &str, body: &str) {
        let path = home.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn the_byos_providers_are_known() {
        let want = vec![
            "claude",
            "codex",
            "zcode",
            "qoder",
            "grokbuild",
            "antigravity",
        ];
        assert_eq!(provider_ids(), want);
        let home = Path::new("/no-home-for-this-test");
        assert!(check_auth_at("cursor", home, no_bin, no_key).is_none());
    }

    #[test]
    fn an_absent_cli_is_reported_plainly() {
        let home = tempfile::tempdir().unwrap();
        let s = check_auth_at("claude", home.path(), no_bin, no_key).unwrap();
        assert!(!s.installed && !s.signed_in);
        assert_eq!(s.method, "none");
        let d = s.detail.unwrap();
        assert!(d.contains("not installed"), "{d}");
        assert!(d.contains("claude"), "{d}");
        assert!(!d.contains("session in"), "{d}");
    }

    #[test]
    fn a_session_file_is_oauth_and_states_the_account() {
        let home = tempfile::tempdir().unwrap();
        let body = r#"{"oauthAccount":{"emailAddress":"owner@example.com",
            "accessToken":"NOTAREALTOKEN-8f3a"},"numStarts":4}"#;
        write(home.path(), ".claude.json", body);
        let s = status_of("claude", home.path());
        assert!(s.installed && s.signed_in);
        assert_eq!(s.method, "oauth");
        assert_eq!(s.account.as_deref(), Some("owner@example.com"));
        assert!(s.detail.as_ref().unwrap().contains("~/.claude.json"));
        // The token in the same file reaches nothing of the response.
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("NOTAREALTOKEN"), "{json}");
    }

    #[test]
    fn a_file_named_like_a_credential_is_never_opened() {
        let dir = tempfile::tempdir().unwrap();
        let body = r#"{"email":"owner@example.com"}"#;
        let open = dir.path().join("claude.json");
        std::fs::write(&open, body).unwrap();
        let got = account_of(&open);
        assert_eq!(got.as_deref(), Some("owner@example.com"));
        for name in ["auth.json", "tokens.json", ".env"] {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            assert_eq!(account_of(&path), None, "{name} was read");
        }
        // Codex keeps its session in exactly such a file: it marks the sign-in, and is not read.
        let home = tempfile::tempdir().unwrap();
        write(home.path(), ".codex/auth.json", body);
        let s = status_of("codex", home.path());
        assert!(s.signed_in && s.method == "oauth");
        assert_eq!(s.account, None);
    }

    #[test]
    fn an_environment_key_is_a_method_and_never_a_value() {
        let home = tempfile::tempdir().unwrap();
        let has = |name: &str| name == "ANTHROPIC_API_KEY";
        let s = check_auth_at("claude", home.path(), all_bins, has).unwrap();
        assert!(s.signed_in);
        assert_eq!(s.method, "api-key");
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("ANTHROPIC_API_KEY"), "{json}");
        assert!(json.contains("never read"), "{json}");
    }

    #[test]
    fn qoder_and_grokbuild_are_discovered_from_home() {
        let home = tempfile::tempdir().unwrap();
        assert!(!status_of("qoder", home.path()).signed_in);
        write(home.path(), ".qoder", "");
        let q = status_of("qoder", home.path());
        assert!(q.signed_in && q.method == "cli", "{q:?}");

        let out = status_of("grokbuild", home.path());
        assert!(!out.signed_in && out.method == "none", "{out:?}");
        let signed = r#"{"signedIn":true,"displayName":"Grok Bot primary",
            "token":"NOTAREALTOKEN-9d4c"}"#;
        write(home.path(), ".config/Grok Bot/desktop-status.json", signed);
        let g = status_of("grokbuild", home.path());
        assert!(g.signed_in && g.method == "app", "{g:?}");
        assert_eq!(g.account.as_deref(), Some("Grok Bot primary"));
        let json = serde_json::to_string(&g).unwrap();
        assert!(!json.contains("NOTAREALTOKEN"), "{json}");
        let plain = r#"{"signedIn":false}"#;
        write(home.path(), ".config/Grok Bot/desktop-status.json", plain);
        assert!(!status_of("grokbuild", home.path()).signed_in);
    }

    #[test]
    fn zcode_counts_as_installed_through_its_bundle() {
        let home = tempfile::tempdir().unwrap();
        let none = check_auth_at("zcode", home.path(), no_bin, no_key).unwrap();
        assert!(!none.installed, "an empty home has no ZCode: {none:?}");
        let bundle = "opt/zcode-appimage/resources/glm/zcode.cjs";
        write(home.path(), bundle, "");
        let s = check_auth_at("zcode", home.path(), no_bin, no_key).unwrap();
        assert!(s.installed, "{s:?}");
        assert!(!s.signed_in);
    }

    #[test]
    fn nothing_credential_shaped_is_ever_an_account() {
        for bad in [
            "NOTAREALTOKEN-8f3a9c2e8b5d4a1f6g",
            "eyJhbGciOi.Nl8iOiJhbSJ9",
            "sk-fake-but-long-enough-to-be-a-key",
            "https://auth.example.com/device",
            "someone",
            "123456789",
            "",
        ] {
            assert!(!is_account(bad), "{bad} would be an account");
        }
        for good in [
            "owner@example.com",
            "Grok Bot primary",
            "a.b+c@example.co.uk",
        ] {
            assert!(is_account(good), "{good} is an address or a name");
        }
    }

    #[test]
    fn a_device_flow_link_and_code_are_parsed_out() {
        let text = "Visit https://www.auth.openai.com/device?user_code=WPVI-NKPL \
                    and enter the code WPVI-NKPL\n";
        let out = parse_login_output("codex", text);
        assert_eq!(out.method, "device-code");
        let want = "https://www.auth.openai.com/device?user_code=WPVI-NKPL";
        assert_eq!(out.auth_url.as_deref(), Some(want));
        assert_eq!(out.user_code.as_deref(), Some("WPVI-NKPL"));
        let how = &out.instructions;
        assert!(how.contains("WPVI-NKPL"), "{how}");
        assert!(how.contains("codex"), "{how}");
    }

    #[test]
    fn a_link_without_a_code_is_still_enough() {
        let text = "Opening https://claude.ai/oauth/authorize?client_id=921fe11e\n";
        let out = parse_login_output("claude", text);
        assert_eq!(out.method, "url");
        assert_eq!(out.user_code, None);
        let u = out.auth_url.unwrap();
        assert!(u.starts_with("https://claude.ai/oauth/"), "{u}");
    }

    #[test]
    fn the_sign_in_link_wins_over_a_documentation_link() {
        let text = "docs at https://qoder.com/cli/reference and then open \
                    https://auth.qoder.sh/device\n";
        let out = parse_login_output("qoder", text);
        let want = "https://auth.qoder.sh/device";
        assert_eq!(out.auth_url.as_deref(), Some(want));
    }

    #[test]
    fn brackets_and_trailing_punctuation_are_not_part_of_the_link() {
        let text = "open <https://auth.grok.com/activate?user_code=ABCD-EFGH>.\n";
        let out = parse_login_output("grokbuild", text);
        let want = "https://auth.grok.com/activate?user_code=ABCD-EFGH";
        assert_eq!(out.auth_url.as_deref(), Some(want));
        assert_eq!(out.user_code.as_deref(), Some("ABCD-EFGH"));
    }

    #[test]
    fn a_link_that_carries_a_credential_is_dropped() {
        let texts = [
            "https://login.example.test/cb?access_token=NOTAREALTOKEN-1",
            "https://login.example.test/cb?code=abc123def456ghi",
            "https://login.example.test/cb#token=NOTAREALTOKEN-2",
            "https://user:pass@login.example.test/device",
            "https://localhost:8410/callback?user_code=ABCD-EFGH",
        ];
        for text in texts {
            let out = parse_login_output("claude", text);
            assert_eq!(out.auth_url, None, "{text} is not shown");
            let json = serde_json::to_string(&out).unwrap();
            assert!(!json.contains("access_token"), "{json}");
            assert!(!json.contains("NOTAREALTOKEN"), "{json}");
        }
    }

    #[test]
    fn dates_uuids_and_tokens_are_not_device_codes() {
        for text in [
            "started 2026-12-15 at 10:30",
            "run 2F1A9B77-4C3D-4E5F-8A6B-7C8D9E0F1A2B",
            "key 7f3a9c2e8b5d4a1f6c3b9e2d",
            "ref F4B2A9C7D8E1F0A5B6C3D4E5",
            "version 1.2-34",
        ] {
            assert_eq!(device_code(text), None, "{text} is not a code");
        }
        let two = device_code("enter ABCD-EFGH");
        assert_eq!(two.as_deref(), Some("ABCD-EFGH"));
        let three = device_code("enter ABCD-EFGH-IJKL");
        assert_eq!(three.as_deref(), Some("ABCD-EFGH-IJKL"));
    }

    #[test]
    fn no_part_of_the_output_survives_the_parse() {
        let text = "token NOTAREALTOKEN-6f2e1d0c9b8a7f6e5d4c\n\
                    paste this: 9f8e7d6c-5b4a-3928-1706-f5e4d3c2b1a0\n\
                    open https://auth.example.test/device?user_code=WXYZ-1234\n";
        let out = parse_login_output("zcode", text);
        assert_eq!(out.user_code.as_deref(), Some("WXYZ-1234"));
        let json = serde_json::to_string(&out).unwrap();
        for held in ["NOTAREALTOKEN", "9f8e7d6c", "5b4a", "paste this"] {
            assert!(!json.contains(held), "{held} reached the response");
        }
    }

    #[test]
    fn an_unknown_provider_still_gets_an_answer_from_the_parse() {
        let out = parse_login_output("lucinacode", "the CLI printed nothing useful\n");
        assert_eq!(out.provider, "lucinacode");
        assert_eq!(out.method, "cli");
        let how = &out.instructions;
        assert!(how.contains("own login command"), "{how}");
        assert!(how.contains("lucinacode"), "{how}");
    }

    #[test]
    fn a_link_over_the_cap_is_not_shown() {
        let tail = "x".repeat(URL_MAX);
        let text = format!(
            "waiting https://auth.example.test/d/{tail} then enter WPVI-NKPL at the site\n"
        );
        let out = parse_login_output("codex", &text);
        assert_eq!(out.user_code.as_deref(), Some("WPVI-NKPL"));
        assert!(out.auth_url.is_none(), "a link over {URL_MAX} is not shown");
    }

    #[tokio::test]
    async fn a_login_command_is_read_until_it_shows_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("prints-a-link");
        crate::testutil::write_exec(
            &bin,
            "#!/bin/sh\nprintf 'open https://auth.example.test/device and enter WPVI-NKPL\\n'\n",
        );
        let text = login_output(&bin, &["auth", "login"]).await;
        let out = parse_login_output("codex", &text);
        assert_eq!(out.user_code.as_deref(), Some("WPVI-NKPL"));
        let want = "https://auth.example.test/device";
        assert_eq!(out.auth_url.as_deref(), Some(want));
    }

    #[tokio::test]
    async fn a_silent_login_command_leaves_only_the_guidance() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("silent-login");
        crate::testutil::write_exec(&bin, "#!/bin/sh\nexit 0\n");
        let text = login_output(&bin, &[]).await;
        let out = parse_login_output("claude", &text);
        assert_eq!(out.method, "cli");
        assert!(out.auth_url.is_none() && out.user_code.is_none());
        let how = &out.instructions;
        assert!(how.contains("claude auth login"), "{how}");
    }

    #[tokio::test]
    async fn a_command_that_would_not_start_is_not_an_error() {
        let bin = Path::new("/nonexistent/claude");
        let text = login_output(bin, &["auth", "login"]).await;
        assert!(text.is_empty());
    }
}
