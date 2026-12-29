//! `juno_*`: Lucina's own tools on Juno, the owner's laptop (Galaxy Book Go,
//! LucinaOS). The same four as secretary-mcp's `android_*` (`juno_tools`,
//! `juno_call`, `juno_screenshot`, `juno_bash`), with the same argument names,
//! and `juno_events` for what the laptop reported (`docs/research/juno-lucina-tools.md`
//! in LucinaOS, "Rights").
//!
//! A call travels through [`JunoLink`] (lucina-server's `JunoBridge`): it is
//! queued for the laptop, which long-polls for work through secretary-server
//! and posts the result back. Registered by the server in the owner's
//! registry only (`LUCINA_JUNO_TOOLS`, default on), never in an MCP registry;
//! an MCP turn that is allowed `juno_browser` gets that one tool alone
//! (lucina-server's `chat/juno_turn.rs`). `juno_browser` is LucinaNet, Lucina's
//! own browser on Juno: it runs through the same [`guarded`] path as `juno_call`,
//! and the typed `value` is kept out of its summary, the audit line, the timeline, the
//! carried loop and the loop guard's text (the page itself may still show a non-secret
//! field's value when it is read back).
//!
//! - Which laptop: the turn's session (`secretary_juno-<device>` from Juno's
//!   Chat) names it, see [`device_of_session`]; any other turn gets the one
//!   that polled most recently.
//! - Rights: while the owner is signed in on Juno, Lucina has his full rights.
//!   [`off_limits`] calls (the other UFS LUNs, the Qualcomm firmware, the PMIC
//!   charge limits) are refused here and never sent, with or without a
//!   decision. [`risky`] calls (installs, reloads, power, wipes, the boot
//!   chain, deletes outside his home) wait for a decision
//!   ([`JunoLink::ask`]): the call again with its `decision_id` runs once the
//!   decision says "Go" for exactly that call ([`call_hash`]). A device that
//!   answers `needs_decision` is handled the same way, the stricter
//!   [`CallEffect`] winning; `owner_only` is never sent.
//! - `juno_call` still asks the owner first for a plain `delete_file`,
//!   `write_file` with `overwrite`, and `wifi_connect`.
//! - A device result reaches the model as its text and its other fields
//!   (`action`, `undoable`, `entities`, `value`, `actions`, …), never the
//!   audit's, the bridge's or the decision flow's ([`NOT_FOR_THE_MODEL`]).
//! - Every text is secret- and OTP-redacted and clipped to [`MAX_TEXT`], the
//!   text and the fields together (the text first). A
//!   screenshot's PNG never reaches the model: the bridge keeps it and the
//!   reply shows it as an image block ([`Effect::Image`]).
//! - `juno_call` checks its arguments against the laptop's listed schemas
//!   (Hermes' `validate_deferred_call_args`, MIT) and sends nothing when a
//!   needed one is missing; unknown schemas pass.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::{
    schema_for, CallOutcome, Ctx, Effect, Origin, SideEffect, Tool, ToolError, ToolResult,
};

/// Longest text a call returns to the model.
pub const MAX_TEXT: usize = 12_000;
/// Default limit of a call (`juno_tools`, `juno_screenshot`, most driver tools).
const DEFAULT_LIMIT: Duration = Duration::from_secs(30);
/// What the bridge leaves of a call's limit for its own answer.
const MARGIN: Duration = Duration::from_secs(2);
/// `juno_bash` without `timeout_seconds`: the device's own cap.
const BASH_MAX_SECS: u64 = 110;
/// `wait` without `timeout_ms`: the device's own cap.
const WAIT_MAX_MS: u64 = 60_000;

/// How a call goes out besides its tool and arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallOpts {
    /// The decision that lets a risky call run (`dc-…`).
    pub decision_id: Option<String>,
    /// Lucina's own step (secret_keep's `juno:` source): the result never
    /// reaches a tool loop, the timeline, tracing or the ops record. Never set
    /// from a tool's arguments.
    pub internal: bool,
}

/// A decision to file for a risky call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// The asking turn's session.
    pub session: String,
    /// The call's one-line summary (the question).
    pub summary: String,
    /// What can and cannot be undone.
    pub context: String,
    /// [`call_hash`] of the call as it will be sent.
    pub hash: String,
    /// The device's own `call_hash`, when the device asked for the decision.
    pub device_hash: Option<String>,
}

/// What `juno_events` asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventQuery {
    /// Only events with a `seq` above this.
    pub since: Option<u64>,
    /// Only this kind, or kinds starting with it and a dot (`app` → `app.focused`).
    pub kind: Option<String>,
    pub app: Option<String>,
    pub max: usize,
}

/// The laptop end of the bridge, implemented by lucina-server's `JunoBridge`.
#[async_trait::async_trait]
pub trait JunoLink: Send + Sync {
    /// Run device tool `tool` on `device` (`None`: the laptop that polled most
    /// recently) and wait at most `timeout` for its result object. `Err`: a
    /// text for the model (offline, timed out, the device's own error).
    async fn call(
        &self,
        device: Option<String>,
        tool: &str,
        args: Value,
        timeout: Duration,
        opts: &CallOpts,
    ) -> Result<Value, String>;
    /// The laptops and when each was last seen (`{"devices": [{id, name, connected, lastSeenSecs, newEvents}]}`).
    fn status(&self) -> Value;
    /// File a decision for a risky call; its id.
    async fn ask(&self, ask: Ask) -> Result<String, String>;
    /// `Ok`: decision `id` was filed for the call with `hash` and the answer
    /// was "Go". `Err`: why the call may not run.
    fn decided(&self, id: &str, hash: &str) -> Result<(), String>;
    /// The laptop's latest events (`{"events": [...], "lost": n}`); reading
    /// them marks them seen.
    fn events(&self, device: Option<&str>, q: &EventQuery) -> Value;
}

/// The Juno device a session belongs to: Juno's Chat sends `juno-<device id>`,
/// which Lucina keeps as `secretary_juno-<device id>`. Anything else: `None`.
pub fn device_of_session(session: &str) -> Option<String> {
    let rest = session.strip_prefix("secretary_").unwrap_or(session);
    let id = rest.strip_prefix("juno-")?;
    (!id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then(|| id.to_owned())
}

/// What a call does, least to most strict. The device reports one with
/// `needs_decision`; the stricter of its class and the server's wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CallEffect {
    Read,
    Write,
    Destructive,
    External,
    /// Never sent: the owner does it himself.
    OwnerOnly,
}

impl CallEffect {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "read" => Self::Read,
            "write" => Self::Write,
            "destructive" => Self::Destructive,
            "external" => Self::External,
            "owner_only" => Self::OwnerOnly,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Destructive => "destructive",
            Self::External => "external",
            Self::OwnerOnly => "owner_only",
        }
    }
}

/// The server's class of a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Plain,
    /// Waits for a decision; the reason is what it touches.
    Risky(&'static str),
    /// Never sent.
    OffLimits(&'static str),
}

impl Class {
    pub fn effect(self) -> CallEffect {
        match self {
            Class::Plain => CallEffect::Read,
            Class::Risky(_) => CallEffect::Destructive,
            Class::OffLimits(_) => CallEffect::OwnerOnly,
        }
    }
}

/// Every string in `v`, lowercased, one per line.
fn strings(v: &Value, out: &mut String) {
    match v {
        Value::String(t) => {
            out.push_str(&t.to_lowercase());
            out.push('\n');
        }
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Object(m) => m.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

/// `tool` and every string of its arguments, lowercased.
fn haystack(tool: &str, args: &Value) -> String {
    let mut h = format!("{}\n", tool.to_lowercase());
    strings(args, &mut h);
    h
}

/// `word` occurs in `h` with no letter or digit right before or after it.
fn has_word(h: &str, word: &str) -> bool {
    let alnum = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    h.match_indices(word).any(|(i, _)| {
        !alnum(h[..i].chars().next_back()) && !alnum(h[i + word.len()..].chars().next())
    })
}

/// `prefix` followed by a digit in `digits` and then no further digit.
fn has_numbered(h: &str, prefix: &str, digits: std::ops::RangeInclusive<char>) -> bool {
    h.match_indices(prefix).any(|(i, _)| {
        let mut rest = h[i + prefix.len()..].chars();
        rest.next().is_some_and(|c| digits.contains(&c))
            && !rest.next().is_some_and(|c| c.is_ascii_digit())
    })
}

/// The whitespace- and quote-separated words of `h` starting with `/dev/`.
fn dev_paths(h: &str) -> impl Iterator<Item = &str> {
    h.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | ';' | '|' | '&' | '(' | ')' | '=' | ',')
    })
    .filter(|w| w.starts_with("/dev/"))
}

/// Why a call is never sent, from any origin and even with a decision: the
/// UFS LUNs other than the data disk (`ufs0lun1`..`5`), the Qualcomm firmware
/// (`/lib/firmware/qcom`, the modem, ADSP and WLAN firmware, `fsg`,
/// `modemst*`), and writes of the PMIC charge and current limits.
pub fn off_limits(tool: &str, args: &Value) -> Option<&'static str> {
    let h = haystack(tool, args);
    if has_numbered(&h, "ufs0lun", '1'..='5')
        || dev_paths(&h).any(|p| has_numbered(p, "lun", '1'..='5'))
    {
        return Some("the laptop's boot and firmware disks (UFS LUN 1-5)");
    }
    let firmware_dir = [
        "/lib/firmware",
        "/vendor/firmware",
        "/firmware/",
        "firmware_mnt",
        "by-partlabel/",
    ]
    .iter()
    .any(|d| h.contains(d));
    if h.contains("/lib/firmware/qcom")
        || has_word(&h, "fsg")
        || has_word(&h, "modemst")
        || has_numbered(&h, "modemst", '1'..='2')
        || (firmware_dir && ["modem", "adsp", "wlan"].iter().any(|w| h.contains(w)))
    {
        return Some("the Qualcomm firmware (modem, ADSP, Wi-Fi)");
    }
    let reads = matches!(tool, "read_file" | "list_dir" | "status");
    let limit = h.contains("constant_charge") || h.contains("input_current_limit");
    let charge_cmd = h.lines().chain(h.split(['&', ';', '|'])).any(|l| {
        let mut w = l.split_whitespace();
        while let Some(x) = w.next() {
            if x.ends_with("lucina-charge") {
                return w
                    .next()
                    .is_some_and(|v| v == "set" || v.starts_with("limit"));
            }
        }
        false
    });
    if charge_cmd || (limit && !reads) {
        return Some("the battery's charge and current limits (PMIC)");
    }
    None
}

/// The tools that wait for a decision whatever their arguments.
fn risky_tool(tool: &str) -> bool {
    matches!(
        tool,
        "generation_install" | "reload" | "reboot" | "poweroff"
    ) || tool.starts_with("wipe")
        || tool.starts_with("format")
}

/// A `delete_file` path outside `/data/home` (relative paths are in his home).
fn outside_home(path: &str) -> bool {
    let p = path.trim();
    p.split('/').any(|c| c == "..")
        || p.starts_with('~') && !(p == "~" || p.starts_with("~/"))
        || p.starts_with('/') && !p.starts_with("/data/home/")
        || p == "~"
        || p.is_empty()
}

/// A shell `rm`/`rmdir`/`unlink`/`shred` whose operand is an absolute path outside `/data/home`.
fn bash_deletes_outside_home(cmd: &str) -> bool {
    cmd.split(['&', ';', '|', '\n', '(', ')', '`']).any(|part| {
        let mut words = part.split_whitespace().map(|w| w.trim_matches(['"', '\'']));
        let Some(first) = words
            .by_ref()
            .find(|w| *w != "sudo" && *w != "doas" && !w.contains('='))
        else {
            return false;
        };
        let prog = first.rsplit('/').next().unwrap_or(first);
        matches!(prog, "rm" | "rmdir" | "unlink" | "shred")
            && words.filter(|w| !w.starts_with('-')).any(|w| {
                (w.starts_with('/') || w.starts_with('~') || w.contains("..")) && outside_home(w)
            })
    })
}

/// Programs that only look: they print what is there and leave his files and laptop as they were.
/// Anything not here (`git`, `curl`, `tar`, `systemctl`, …) is treated as a change: a command whose
/// effect is unclear is never called a read.
const LOOK_COMMANDS: [&str; 67] = [
    "ls",
    "ll",
    "tree",
    "cat",
    "head",
    "tail",
    "less",
    "more",
    "bat",
    "wc",
    "file",
    "stat",
    "du",
    "df",
    "find",
    "locate",
    "readlink",
    "realpath",
    "basename",
    "dirname",
    "which",
    "whereis",
    "type",
    "pwd",
    "echo",
    "printf",
    "date",
    "uname",
    "hostname",
    "uptime",
    "nproc",
    "tty",
    "whoami",
    "id",
    "groups",
    "env",
    "printenv",
    "free",
    "ps",
    "pgrep",
    "lscpu",
    "lsblk",
    "lsusb",
    "lspci",
    "ip",
    "ss",
    "netstat",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "ag",
    "diff",
    "sort",
    "uniq",
    "cut",
    "tr",
    "awk",
    "sed",
    "jq",
    "yq",
    "md5sum",
    "sha256sum",
    "base64",
    "xxd",
    "hexdump",
    "strings",
];

/// A command only looks when every segment starts with a looking program, writes nothing to a
/// file, and carries none of the flags that turn a looking program into a changing one.
pub fn looks_only_command(cmd: &str) -> bool {
    let cmd = cmd.trim();
    !cmd.is_empty() && harmless_redirects_only(cmd) && segments(cmd).all(looks_only_segment)
}

/// `>&3` and `> /dev/null` send nothing into his files; every other `>` does.
fn harmless_redirects_only(cmd: &str) -> bool {
    let b = cmd.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'>' {
            let mut j = i + 1;
            while j < b.len() && b[j] == b' ' {
                j += 1;
            }
            let to_fd = j < b.len() && (b[j] == b'&' || b[j].is_ascii_digit());
            if !(to_fd || b.get(j..).is_some_and(|r| r.starts_with(b"/dev/null"))) {
                return false;
            }
            i = j;
        }
        i += 1;
    }
    true
}

fn segments(cmd: &str) -> impl Iterator<Item = &str> {
    cmd.split(['&', ';', '|', '\n', '(', ')', '`'])
}

fn looks_only_segment(seg: &str) -> bool {
    let mut words = seg.split_whitespace().map(|w| w.trim_matches(['"', '\'']));
    let mut prog = None;
    for w in words.by_ref() {
        // `sudo`, `doas` and a leading `VAR=value` are not the program.
        if w == "sudo" || w == "doas" || w.contains('=') {
            continue;
        }
        prog = Some(w.rsplit('/').next().unwrap_or(w));
        break;
    }
    // An empty piece between two separators says nothing either way.
    let Some(prog) = prog else { return true };
    if !LOOK_COMMANDS.contains(&prog) {
        return false;
    }
    let flag = |names: &[&str]| {
        words
            .clone()
            .any(|w| names.iter().any(|n| w == *n || w.starts_with(n)))
    };
    match prog {
        "find" => !flag(&[
            "-delete", "-exec", "-execdir", "-ok", "-okdir", "-fprint", "-fprintf", "-fls",
        ]),
        "sed" => !flag(&["-i", "--in-place"]),
        "sort" => !flag(&["-o", "--output"]),
        "date" => !flag(&["-s", "--set"]),
        _ => true,
    }
}

/// Why a call waits for a decision: installs, reloads, power and wipes; a
/// `delete_file`, `write_file` or `juno_bash` that names the boot chain
/// (`/boot`, the ESP, the kernel command line), her installed apps
/// (`/data/lucina/apps`), the data disk (`/dev/ufs0lun0`), the installer,
/// `lucina-data clean`, `mkfs` or `dd of=`, or deletes outside `/data/home`.
pub fn risky(tool: &str, args: &Value) -> Option<&'static str> {
    if risky_tool(tool) {
        return Some("installs, reloads, power and wipes");
    }
    if !matches!(tool, "delete_file" | "write_file" | "bash") {
        return None;
    }
    let h = haystack("", args);
    let named = [
        ("/boot", "the boot partition"),
        ("/efi", "the EFI system partition"),
        ("partlabel/esp", "the EFI system partition"),
        ("/data/lucina/apps", "Lucina's installed apps"),
        ("/dev/ufs0lun0", "the data disk"),
        ("lucina-install-disk", "the installer"),
        ("lucina-data clean", "wiping the data partition"),
        ("mkfs", "formatting a disk"),
        ("cmdline", "the kernel command line"),
    ];
    if let Some((_, why)) = named.iter().find(|(n, _)| h.contains(n)) {
        return Some(why);
    }
    if has_word(&h, "esp") {
        return Some("the EFI system partition");
    }
    if h.split(['&', ';', '|', '\n'])
        .any(|p| has_word(p, "dd") && p.contains("of="))
    {
        return Some("writing a disk image (dd of=)");
    }
    let deletes_out = match tool {
        "delete_file" => outside_home(s(args, "path")),
        "bash" => bash_deletes_outside_home(&s(args, "command").to_lowercase()),
        _ => false,
    };
    deletes_out.then_some("a delete outside his home folder")
}

/// The server's class of a device call (off-limits first).
pub fn classify(tool: &str, args: &Value) -> Class {
    if let Some(why) = off_limits(tool, args) {
        return Class::OffLimits(why);
    }
    risky(tool, args).map_or(Class::Plain, Class::Risky)
}

/// The canonical hash of a device call, as the laptop computes it:
/// sha256 hex of `{"tool": tool, "args": args}` serialised by serde_json
/// (maps sorted: no crate in the build enables `preserve_order`).
pub fn call_hash(tool: &str, args: &Value) -> String {
    hash_of(&json!({"tool": tool, "args": args}))
}

/// The hash of an intent: `{"tool": "intent", "name": name, "args": args}`.
pub fn intent_hash(name: &str, args: &Value) -> String {
    hash_of(&json!({"tool": "intent", "name": name, "args": args}))
}

fn hash_of(v: &Value) -> String {
    let text = serde_json::to_string(v).unwrap_or_default();
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A driver tool name: `[a-z0-9_]{1,64}`.
fn tool_name_ok(tool: &str) -> bool {
    (1..=64).contains(&tool.len())
        && tool
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Redact credential values her registry knows and OTP-looking codes, then
/// clip to [`MAX_TEXT`].
pub fn clean_text(s: &str) -> String {
    let mut v = Value::String(s.to_owned());
    lucina_secrets::redactor().redact_json(&mut v);
    let s = v.as_str().unwrap_or_default();
    let s = lucina_phone_core::redact_otps(s);
    if s.chars().count() <= MAX_TEXT {
        return s.into_owned();
    }
    s.chars().take(MAX_TEXT).collect::<String>() + "\n[truncated]"
}

/// [`clean_text`] on every string of `v`.
fn clean_json(v: &mut Value) {
    match v {
        Value::String(t) => *t = clean_text(t),
        Value::Array(a) => a.iter_mut().for_each(clean_json),
        Value::Object(m) => m.values_mut().for_each(clean_json),
        _ => {}
    }
}

fn link(ctx: &Ctx) -> Result<&Arc<dyn JunoLink>, ToolError> {
    ctx.env.juno.as_ref().ok_or_else(|| {
        ToolError::diag(
            "NOT_CONFIGURED",
            "the Juno bridge is not running on this server",
        )
        .with_context(json!({"tool": "juno"}))
        .with_expected("the Juno bridge running here (LUCINA_JUNO_TOOLS) and the laptop polling it")
        .with_hint(
            "No juno_* tool can work on this server: tell Giuseppe to sign in on Juno so it \
                 reaches this server, and never say a call on the laptop ran.",
        )
    })
}

/// Why the laptop did not answer, or answered with its own failure. The device's
/// text stays (it is already redacted); the code says which kind of stop it is.
fn device_err(tool: &str, e: &str) -> ToolError {
    let lower = e.to_ascii_lowercase();
    let shown = clean_text(e);
    let (code, hint) = if lower.contains("offline") {
        (
            "UPSTREAM_UNAVAILABLE",
            "Call juno_tools: it shows when the laptop was last seen. Until it polls again nothing \
             can run on it — tell Giuseppe to wake Juno instead of retrying.",
        )
    } else if lower.contains("did not answer in time") || lower.contains("timed out") {
        (
            "UPSTREAM_UNAVAILABLE",
            "The laptop may still be working on it: call juno_tools or juno_events to see what it \
             did, and do not send the same call a second time on the doubt.",
        )
    } else if lower.contains("busy") {
        (
            "RATE_LIMITED",
            "Juno takes one call at a time: wait for the one it is on, then make this single call.",
        )
    } else if lower.contains("no such") || lower.contains("not found") {
        (
            "NOT_FOUND",
            "Call juno_tools to list the tools this laptop has now, or juno_call with tool \
             \"list_apps\" for its apps: names change as apps close.",
        )
    } else if lower.contains("permission")
        || lower.contains("denied")
        || lower.contains("not allowed")
    {
        (
            "PERMISSION_DENIED",
            "Juno refused it with its own rights: tell Giuseppe what you wanted; he can allow it or \
             do it himself.",
        )
    } else {
        (
            "UPSTREAM_ERROR",
            "Call juno_tools with `name` set to this tool: its schema is what the laptop accepts, \
             and its devices list says whether Juno is connected.",
        )
    };
    ToolError::diag(code, format!("Juno ({tool}): {shown}"))
        .with_context(json!({"tool": "juno_call", "device_tool": tool}))
        .with_expected("Juno online and answering (juno_tools shows which laptop is connected)")
        .with_hint(hint)
}

/// A device result's fields the model does not get: the ones [`answer`] sets
/// itself, the audit's (`target`, `undo`, `effect`, `redacted`), and the
/// bridge's and the decision flow's.
const NOT_FOR_THE_MODEL: &[&str] = &[
    "text",
    "image",
    "tool",
    "target",
    "undo",
    "effect",
    "redacted",
    "internal",
    "decisionId",
    "decision_id",
    "needs_decision",
    "call_hash",
];

/// A field that does not fit the rest of the [`MAX_TEXT`] budget is cut to
/// its JSON's first characters, when at least this many are left.
const MIN_CLIPPED: usize = 200;

/// `r`'s structured fields (not [`NOT_FOR_THE_MODEL`], not `skip`), redacted,
/// into `out`, within what the text left of [`MAX_TEXT`]. A field that does
/// not fit goes as its clipped JSON text, and the ones after it are named in
/// `omitted`.
fn add_fields(out: &mut Value, r: &Value, skip: &[&str]) {
    let Some(fields) = r.as_object() else {
        return;
    };
    let mut left = MAX_TEXT.saturating_sub(chars(&out["text"]));
    let mut omitted = Vec::new();
    for (k, v) in fields {
        if NOT_FOR_THE_MODEL.contains(&k.as_str()) || skip.contains(&k.as_str()) || v.is_null() {
            continue;
        }
        if !omitted.is_empty() {
            omitted.push(k.clone());
            continue;
        }
        let mut v = v.clone();
        clean_json(&mut v);
        let size = v.to_string().chars().count() + k.chars().count();
        if size <= left {
            left -= size;
            out[k.as_str()] = v;
        } else if left >= MIN_CLIPPED {
            // Counted as stored: the JSON text's quotes are escaped once more.
            let json = v.to_string();
            let mut n = left;
            let clipped = loop {
                let c = json!(format!(
                    "{}…[clipped]",
                    json.chars().take(n).collect::<String>()
                ));
                let over = (c.to_string().chars().count() + k.chars().count()).saturating_sub(left);
                if over == 0 || n == 0 {
                    break c;
                }
                n = n.saturating_sub(over);
            };
            out[k.as_str()] = clipped;
            left = 0;
            omitted.push(String::new());
        } else {
            omitted.push(k.clone());
        }
    }
    omitted.retain(|k| !k.is_empty());
    if !omitted.is_empty() {
        out["omitted"] = json!(omitted);
    }
}

/// What the model reads of a device result: its text, whether it had an
/// image, and its other fields ([`add_fields`], `skip` aside). A kept
/// screenshot (`image.src`, set by the bridge) goes to the reply.
fn answer(ctx: &Ctx, tool: &str, r: &Value, empty: &str, skip: &[&str]) -> Value {
    let text = r["text"]
        .as_str()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or(empty);
    let image = r["image"].is_object();
    if let Some(src) = r["image"]["src"].as_str() {
        ctx.push_effect(Effect::Image {
            src: src.to_owned(),
            alt: "Juno's screen".into(),
            caption: "Juno, the laptop's screen".into(),
        });
    }
    let mut out = json!({"tool": tool, "text": clean_text(text), "image": image});
    add_fields(&mut out, r, skip);
    out
}

async fn run(ctx: &Ctx, tool: &str, args: Value, limit: Duration) -> Result<Value, ToolError> {
    send(ctx, tool, args, limit, &CallOpts::default()).await
}

async fn send(
    ctx: &Ctx,
    tool: &str,
    args: Value,
    limit: Duration,
    opts: &CallOpts,
) -> Result<Value, ToolError> {
    let device = device_of_session(&ctx.session_id);
    link(ctx)?
        .call(device, tool, args, limit.saturating_sub(MARGIN), opts)
        .await
        .map_err(|e| device_err(tool, &e))
}

/// What can and cannot be undone, for the decision's context.
fn undo_note(why: &str) -> String {
    format!(
        "Lucina wants to run this on Juno, the owner's laptop. It touches {why}: it cannot be undone from Lucina's side (a deleted file or a wiped, formatted or overwritten partition is gone; a reboot or poweroff ends what is running; an install replaces the running generation, which the boot menu can still roll back). Nothing is sent until the answer is Go."
    )
}

/// File a decision for `tool` with `args` and say so to the model.
async fn ask_first(
    ctx: &Ctx,
    tool: &str,
    args: &Value,
    why: &str,
    device_hash: Option<String>,
) -> ToolResult {
    let summary = driver_summary(tool, args);
    let id = link(ctx)?
        .ask(Ask {
            session: ctx.session_id.clone(),
            summary: format!("Juno: {summary}"),
            context: undo_note(why),
            hash: call_hash(tool, args),
            device_hash,
        })
        .await
        .map_err(|e| {
            ToolError::diag(
                "UPSTREAM_ERROR",
                format!("could not ask for a decision: {e}"),
            )
            .with_context(json!({"tool": "juno_call", "device_tool": tool}))
            .with_expected(
                "the decision flow taking the question (it is how a risky Juno call is asked)",
            )
            .with_hint(
                "Nothing is waiting on Giuseppe and nothing was sent: tell him the call and why \
                     you wanted it.",
            )
        })?;
    Ok(json!({
        "tool": tool,
        "decision_id": id,
        "text": format!("waiting on decision {id}: \"{summary}\" touches {why} and needs a Go. Tell Giuseppe; once it is decided, make the same call again with decision_id {id}."),
    }))
}

/// A driver call with its rights: off-limits never goes out, a risky one (or
/// one the device asks a decision for) waits for a "Go" on exactly this call.
async fn guarded(
    ctx: &Ctx,
    tool: &str,
    args: Value,
    decision_id: Option<&str>,
    limit: Duration,
    empty: &str,
) -> ToolResult {
    let class = classify(tool, &args);
    if let Class::OffLimits(why) = class {
        return Err(ToolError::diag(
            "PERMISSION_DENIED",
            format!(
                "{} is off limits: it touches {why}, which stays with Giuseppe; nothing was sent",
                driver_summary(tool, &args)
            ),
        )
        .with_context(json!({"tool": "juno_call", "device_tool": tool}))
        .with_expected(
            "a call that leaves the firmware, the other disks and the charge limits alone — no \
             decision unlocks these",
        )
        .with_hint(
            "Tell Giuseppe what you wanted and why: he runs it himself on the laptop. Ask him \
             instead for what you actually need to know.",
        ));
    }
    let decision_id = decision_id.map(str::trim).filter(|d| !d.is_empty());
    if let Some(id) = decision_id {
        link(ctx)?
            .decided(id, &call_hash(tool, &args))
            .map_err(|e| {
                ToolError::diag(
                    "PRECONDITION_FAILED",
                    format!("decision {id} does not let this run: {e}"),
                )
                .with_context(json!({"tool": "juno_call", "device_tool": tool, "decision_id": id}))
                .with_expected(
                    "the very call that was decided, with the same tool and arguments: a changed \
                     argument is another call and needs its own decision",
                )
                .with_hint(
                    "If the answer was Don't, tell Giuseppe and stop. If this is a different call, \
                     make it without decision_id so a new decision is filed.",
                )
            })?;
    } else if let Class::Risky(why) = class {
        return ask_first(ctx, tool, &args, why, None).await;
    }
    let opts = CallOpts {
        decision_id: decision_id.map(str::to_owned),
        internal: false,
    };
    let r = send(ctx, tool, args.clone(), limit, &opts).await?;
    if r["needs_decision"] == json!(true) {
        let device = CallEffect::parse(s(&r, "effect")).unwrap_or(CallEffect::Destructive);
        let effect = device.max(class.effect());
        if effect == CallEffect::OwnerOnly {
            return Err(ToolError::diag(
                "PERMISSION_DENIED",
                format!(
                    "Juno says {} is for Giuseppe alone (owner_only); it was not run",
                    driver_summary(tool, &args)
                ),
            )
            .with_context(json!({"tool": "juno_call", "device_tool": tool}))
            .with_expected("a call Lucina may make on his laptop; this one he does himself")
            .with_hint(
                "Tell Giuseppe the call and why you wanted it; he does it on the laptop — no \
                     decision makes this one runnable.",
            ));
        }
        if decision_id.is_some() {
            return Err(ToolError::diag(
                "PRECONDITION_FAILED",
                "Juno asked again for a decision on a call that already had one; it was not run",
            )
            .with_context(json!({"tool": "juno_call", "device_tool": tool}))
            .with_expected(
                "one decision per call: the laptop will not ask twice for the same one it was \
                 shown, so the answer it got stands",
            )
            .with_hint(
                "Report to Giuseppe that Juno asked again and stop; do not send the call a third \
                 time with another decision_id.",
            ));
        }
        let device_hash = r["call_hash"]
            .as_str()
            .filter(|h| (1..=128).contains(&h.len()))
            .map(str::to_owned);
        let why = match effect {
            CallEffect::External => "something outside the laptop (Juno's own judgement)",
            CallEffect::Destructive => "something that cannot be undone (Juno's own judgement)",
            _ => "something Juno wants a decision for",
        };
        return ask_first(ctx, tool, &args, why, device_hash).await;
    }
    if tool == "intents" {
        intents_answered(ctx);
        keep_intents(ctx, &r);
        keep_intent_schemas(ctx, &r);
    }
    Ok(answer(ctx, tool, &r, empty, &[]))
}

fn s<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

fn chars(v: &Value) -> usize {
    v.as_str().map_or(0, |t| t.chars().count())
}

/// One line for a driver tool call, without payloads (typed text, file
/// contents, the command's arguments): `type_text (42 chars)`. The tools'
/// `summarize` and the bridge's `juno_audit` log both use it.
pub fn driver_summary(tool: &str, a: &Value) -> String {
    let tool: String = tool.chars().take(64).collect();
    let named = |k: &str| {
        let v: String = s(a, k).chars().take(120).collect();
        (!v.is_empty()).then(|| format!(" {v}"))
    };
    let detail = match tool.as_str() {
        "type_text" => Some(format!(" ({} chars)", chars(&a["text"]))),
        "write_file" => Some(format!(
            "{} ({} chars{})",
            named("path").unwrap_or_default(),
            chars(&a["text"]).max(chars(&a["base64"])),
            if a["overwrite"] == json!(true) {
                ", overwrite"
            } else {
                ""
            }
        )),
        "notify" => Some(format!(
            " ({} chars)",
            chars(&a["title"]) + chars(&a["body"])
        )),
        "click" | "move_pointer" => Some(format!(" {},{}", a["x"], a["y"])),
        "browser_navigate" => Some(format!(" {}", url_for_log(s(a, "url")))),
        "ui_act" => {
            let id = a["id"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| a["id"].as_u64().map(|n| n.to_string()))
                .map(|i| format!(" {}", i.chars().take(120).collect::<String>()));
            let typed = a.get("value").map(|v| format!(" ({} chars)", chars(v)));
            Some(format!(
                "{}{}{}",
                id.unwrap_or_default(),
                named("action").unwrap_or_default(),
                typed.unwrap_or_default()
            ))
        }
        "bash" => {
            let cmd = s(a, "command").trim();
            let program: String = cmd
                .split_whitespace()
                .next()
                .unwrap_or("")
                .chars()
                .take(40)
                .collect();
            Some(format!(" {program} ({} chars)", cmd.chars().count()))
        }
        _ => ["path", "id", "ssid", "key", "percent"]
            .into_iter()
            .find_map(|k| named(k).or_else(|| a[k].as_u64().map(|n| format!(" {n}")))),
    };
    format!("{tool}{}", detail.unwrap_or_default())
}
/// How long the laptop's last `tools` and `intents` answers are kept for a turn's system text.
pub const LISTS_TTL: Duration = Duration::from_secs(10 * 60);

/// After an internal `intents` prefetch timed out or failed, [`fetch_lists`]
/// skips it for this long (the laptop's listing probes every app and can take
/// a minute, and lucina-devd runs one call at a time).
pub const INTENTS_BACKOFF: Duration = Duration::from_secs(10 * 60);

/// After the laptop answered "busy" to a prefetch, [`fetch_lists`] sends none for this long.
pub const BUSY_BACKOFF: Duration = Duration::from_secs(60);

/// One line of a listed tool or intent at most this long.
const LIST_LINE: usize = 160;

/// The laptop's last full `tools` list and the intents it listed, per device ("" is the bridge's pick).
#[derive(Default)]
struct Lists {
    tools: Option<(Instant, Vec<String>)>,
    /// Intent name → its line; `intents` lists the shell's and the front app's, so answers add up.
    intents: Option<(Instant, BTreeMap<String, String>)>,
    /// No internal `intents` prefetch before this (it timed out or failed).
    intents_skip: Option<Instant>,
    /// No prefetch at all before this (the laptop said it was busy).
    paused: Option<Instant>,
}

static LISTS: LazyLock<Mutex<HashMap<String, Lists>>> = LazyLock::new(Default::default);

fn lists() -> std::sync::MutexGuard<'static, HashMap<String, Lists>> {
    LISTS.lock().unwrap_or_else(|e| e.into_inner())
}

fn list_key(ctx: &Ctx) -> String {
    device_of_session(&ctx.session_id).unwrap_or_default()
}

fn fresh<T>(v: &Option<(Instant, T)>) -> Option<&T> {
    v.as_ref()
        .filter(|(at, _)| at.elapsed() <= LISTS_TTL)
        .map(|(_, t)| t)
}

/// `text`'s first line, clipped to [`LIST_LINE`] characters.
fn one_line(text: &str) -> String {
    let line = clean_text(text.lines().next().unwrap_or("").trim());
    match line.char_indices().nth(LIST_LINE) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line,
    }
}

/// The available tools of a full `tools` answer, one line each.
fn tool_lines(r: &Value) -> Vec<String> {
    r["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["available"] != json!(false))
        .filter_map(|t| {
            let name = t["name"].as_str()?;
            Some(one_line(&format!(
                "{name}: {}",
                t["description"].as_str().unwrap_or("")
            )))
        })
        .collect()
}

/// An `intents` answer's intents: `notes.create(title*, body*) [write]: …` (`*`: needed).
fn intent_lines(r: &Value) -> Vec<(String, String)> {
    r["intents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let name = i["name"].as_str()?;
            let needed: Vec<&str> = i["args"]["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let args: Vec<String> = i["args"]["properties"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| {
                    let mark = if needed.contains(&k.as_str()) {
                        "*"
                    } else {
                        ""
                    };
                    format!("{k}{mark}")
                })
                .collect();
            let effect = i["effect"].as_str().unwrap_or("");
            let line = one_line(&format!(
                "{name}({}) [{effect}]: {}",
                args.join(", "),
                i["description"].as_str().unwrap_or("")
            ));
            Some((name.to_owned(), line))
        })
        .collect()
}

fn keep_tools(ctx: &Ctx, r: &Value) {
    let lines = tool_lines(r);
    if !lines.is_empty() {
        lists().entry(list_key(ctx)).or_default().tools = Some((Instant::now(), lines));
    }
}

/// The laptop answered an `intents` call: prefetching it is fine again.
fn intents_answered(ctx: &Ctx) {
    if let Some(l) = lists().get_mut(&list_key(ctx)) {
        l.intents_skip = None;
    }
}

/// An internal prefetch of `intents` (or `tools`) failed with `e`: a "busy"
/// laptop pauses both for [`BUSY_BACKOFF`]; any other failure of `intents`
/// skips it for [`INTENTS_BACKOFF`].
fn prefetch_failed(ctx: &Ctx, intents: bool, e: &ToolError) {
    let now = Instant::now();
    let mut map = lists();
    let l = map.entry(list_key(ctx)).or_default();
    if e.0.to_lowercase().contains("busy") {
        l.paused = Some(now + BUSY_BACKOFF);
    } else if intents {
        l.intents_skip = Some(now + INTENTS_BACKOFF);
    }
}

fn keep_intents(ctx: &Ctx, r: &Value) {
    let lines = intent_lines(r);
    if lines.is_empty() {
        return;
    }
    let mut map = lists();
    let entry = map.entry(list_key(ctx)).or_default();
    let mut all = fresh(&entry.intents).cloned().unwrap_or_default();
    all.extend(lines);
    entry.intents = Some((Instant::now(), all));
}

/// One listed schema with when it was listed.
type SchemaEntry = (Instant, Value);
/// The laptop's listed schemas per device: `"tool:<name>"` → a `tools`
/// entry's `inputSchema`, `"intent:<name>"` → an `intents` entry's `args`.
type SchemaMap = HashMap<String, HashMap<String, SchemaEntry>>;

static SCHEMAS: LazyLock<Mutex<SchemaMap>> = LazyLock::new(Default::default);

fn schemas() -> std::sync::MutexGuard<'static, SchemaMap> {
    SCHEMAS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keep the schemas of a `tools` answer (full or filtered): each entry with an
/// object `inputSchema` is inserted or overwritten.
fn keep_tool_schemas(ctx: &Ctx, r: &Value) {
    let mut map = schemas();
    let entry = map.entry(list_key(ctx)).or_default();
    for t in r["tools"].as_array().into_iter().flatten() {
        if let (Some(name), Some(schema)) = (t["name"].as_str(), t["inputSchema"].as_object()) {
            entry.insert(
                format!("tool:{name}"),
                (Instant::now(), Value::Object(schema.clone())),
            );
        }
    }
}

/// Keep the schemas of an `intents` answer; answers add up like `keep_intents`.
fn keep_intent_schemas(ctx: &Ctx, r: &Value) {
    let mut map = schemas();
    let entry = map.entry(list_key(ctx)).or_default();
    for i in r["intents"].as_array().into_iter().flatten() {
        if let (Some(name), Some(schema)) = (i["name"].as_str(), i["args"].as_object()) {
            entry.insert(
                format!("intent:{name}"),
                (Instant::now(), Value::Object(schema.clone())),
            );
        }
    }
}

/// A fresh schema for `key` (`"tool:<name>"` or `"intent:<name>"`), when listed
/// within [`LISTS_TTL`].
fn fresh_schema(ctx: &Ctx, key: &str) -> Option<Value> {
    let map = schemas();
    let (at, schema) = map.get(&list_key(ctx))?.get(key)?;
    (at.elapsed() <= LISTS_TTL).then(|| schema.clone())
}

/// The schema's compact JSON clipped to 1500 chars ("…" when clipped).
fn schema_text(schema: &Value) -> String {
    let json = schema.to_string();
    match json.char_indices().nth(1500) {
        Some((i, _)) => format!("{}…", &json[..i]),
        None => json,
    }
}

/// Check `args` against the laptop's listed schema for `tool` before sending
/// (Hermes' `validate_deferred_call_args`): a missing needed argument or a
/// schema mismatch refuses the call and nothing is sent. An unknown or
/// uncompilable schema passes.
fn check_args(ctx: &Ctx, tool: &str, args: &Value) -> Result<(), ToolError> {
    let (label, key, checked) = if tool == "intent" {
        let Some(name) = args["name"].as_str() else {
            return Ok(());
        };
        let checked = args
            .get("args")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| json!({}));
        (format!("intent {name}"), format!("intent:{name}"), checked)
    } else {
        (
            format!("driver tool {tool}"),
            format!("tool:{tool}"),
            args.clone(),
        )
    };
    let Some(schema) = fresh_schema(ctx, &key) else {
        return Ok(());
    };
    let Ok(validator) = jsonschema::validator_for(&schema) else {
        return Ok(());
    };
    let takes = schema_text(&schema);
    let missing: Vec<&str> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|r| !checked.as_object().is_some_and(|m| m.contains_key(*r)))
        .collect();
    if !missing.is_empty() {
        let shown = clean_text(&format!(
            "{label} is missing required argument(s): {}. Nothing was sent to Juno.",
            missing.join(", ")
        ));
        return Err(ToolError::diag("MISSING_REQUIRED_ARG", shown)
            .with_context(json!({"tool": "juno_call", "device_tool": tool}))
            .with_expected(clean_text(&format!("the arguments it takes: {takes}")))
            .with_hint(format!(
                "Call juno_call again with {} set; juno_tools with `name` set to \"{tool}\" lists \
                 the schema again.",
                missing
                    .iter()
                    .map(|m| format!("`{m}`"))
                    .collect::<Vec<_>>()
                    .join(" and ")
            )));
    }
    let errors: Vec<String> = validator
        .iter_errors(&checked)
        .take(2)
        .map(|e| format!("{e} at {}", e.instance_path()))
        .collect();
    if !errors.is_empty() {
        let shown = clean_text(&format!(
            "{label}: arguments do not match its schema: {}. Nothing was sent to Juno.",
            errors.join("; ")
        ));
        return Err(ToolError::diag("INVALID_ARG_VALUE", shown)
            .with_context(json!({"tool": "juno_call", "device_tool": tool}))
            .with_expected(clean_text(&format!(
                "arguments matching the schema it takes: {takes}"
            )))
            .with_hint(format!(
                "Call juno_tools with `name` set to \"{tool}\" for the exact fields, then \
                 juno_call again with only those."
            )));
    }
    Ok(())
}

/// The laptop's tools and intents from its last answers (at most [`LISTS_TTL`]
/// old) for the session's device, as system text; `None` when neither is kept.
pub fn known_lists(session: &str) -> Option<String> {
    let map = lists();
    let l = map.get(&device_of_session(session).unwrap_or_default())?;
    let mut out = Vec::new();
    if let Some(tools) = fresh(&l.tools) {
        out.push(format!(
            "The laptop's driver tools now (juno_call runs them):\n{}",
            tools.join("\n")
        ));
    }
    if let Some(intents) = fresh(&l.intents) {
        let lines: Vec<&str> = intents.values().map(String::as_str).collect();
        out.push(format!(
            "Its app intents (juno_call intent {{name, args}}; * marks a needed argument):\n{}",
            lines.join("\n")
        ));
    }
    (!out.is_empty()).then(|| out.join("\n\n"))
}

/// Fetch the laptop's tool list and intents (read-only, Lucina's own calls)
/// when [`known_lists`] has neither fresh; errors leave them unknown. A
/// laptop that said "busy" gets neither for [`BUSY_BACKOFF`], and `intents`
/// is not asked for [`INTENTS_BACKOFF`] after it timed out or failed: the
/// laptop keeps working on a call it stopped waiting for and answers every
/// later one "busy", so a slow prefetch would block her real calls.
pub async fn fetch_lists(ctx: &Ctx, limit: Duration) {
    let (skip_tools, skip_intents) = {
        let map = lists();
        let l = map.get(&list_key(ctx));
        let now = Instant::now();
        let before = |t: Option<Instant>| t.is_some_and(|t| now < t);
        if l.is_some_and(|l| before(l.paused)) {
            return;
        }
        (
            l.is_some_and(|l| fresh(&l.tools).is_some()),
            l.is_some_and(|l| fresh(&l.intents).is_some() || before(l.intents_skip)),
        )
    };
    let opts = CallOpts {
        decision_id: None,
        internal: true,
    };
    let get_tools = async {
        if !skip_tools {
            match send(ctx, "tools", json!({"name": null}), limit, &opts).await {
                Ok(r) => {
                    keep_tools(ctx, &r);
                    keep_tool_schemas(ctx, &r);
                }
                Err(e) => prefetch_failed(ctx, false, &e),
            }
        }
    };
    let get_intents = async {
        if !skip_intents {
            match send(ctx, "intents", json!({}), limit, &opts).await {
                Ok(r) => {
                    intents_answered(ctx);
                    keep_intents(ctx, &r);
                    keep_intent_schemas(ctx, &r);
                }
                Err(e) => prefetch_failed(ctx, true, &e),
            }
        }
    };
    tokio::join!(get_tools, get_intents);
}

#[derive(Deserialize, JsonSchema)]
struct ToolsArgs {
    /// A substring of a tool name, to get the full input schemas of the matching tools.
    #[serde(default)]
    name: Option<String>,
}

pub struct JunoToolsTool;

/// The laptop's new events since they were last read, as one line.
fn events_line(status: &Value) -> Option<String> {
    let n: u64 = status["devices"]
        .as_array()?
        .iter()
        .filter_map(|d| d["newEvents"].as_u64())
        .sum();
    (n > 0).then(|| {
        format!("{n} new events from the laptop since the last look (juno_events reads them).")
    })
}

#[async_trait::async_trait]
impl Tool for JunoToolsTool {
    fn name(&self) -> &'static str {
        "juno_tools"
    }

    fn description(&self) -> &'static str {
        "Juno, Giuseppe's laptop (Galaxy Book Go, LucinaOS): the driver tools it has right now (screen, input, apps, files, status, settings), from the laptop itself, plus whether it is connected, when it was last seen and how many new events it reported. Call it before juno_call when unsure which tools or arguments exist; `name` gives the full input schemas of the matching tools. When it lists ui_tree/ui_act or intent as available, prefer those."
    }

    fn parameters(&self) -> Value {
        schema_for::<ToolsArgs>()
    }

    fn side_effect(&self) -> SideEffect {
        SideEffect::Device
    }

    /// Asking which tools Juno has changes nothing on it.
    fn outcome(&self, _: &Value, _: &Value) -> CallOutcome {
        CallOutcome::Nothing
    }

    fn summarize(&self, args: &Value) -> String {
        match s(args, "name").trim() {
            "" => "juno_tools".into(),
            n => format!("juno_tools {}", n.chars().take(64).collect::<String>()),
        }
    }

    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a: ToolsArgs = super::args_for("juno_tools", args)?;
        let name = a.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
        if name.is_some_and(|n| n.len() > 64) {
            return Err(
                ToolError::diag("INVALID_ARG_VALUE", "`name` is a short substring of a tool name")
                    .with_context(json!({"tool": "juno_tools", "argument": "name"}))
                    .with_received(json!({"name": name.map(|n| n.chars().take(80).collect::<String>())}))
                    .with_expected("`name`: up to 64 characters to match tool names against, or absent for the full list")
                    .with_hint("Call juno_tools with a short `name` such as \"ui\", or without it."),
            );
        }
        let status = link(ctx)?.status();
        let r = run(ctx, "tools", json!({"name": name}), DEFAULT_LIMIT).await?;
        keep_tool_schemas(ctx, &r);
        if name.is_none() {
            keep_tools(ctx, &r);
        }
        // The full list's schemas only when asked for by `name`: its text names them all.
        let skip: &[&str] = if name.is_none() { &["tools"] } else { &[] };
        let mut out = answer(ctx, "tools", &r, "No tools listed.", skip);
        if let Some(line) = events_line(&status) {
            out["text"] = json!(format!("{}\n{line}", out["text"].as_str().unwrap_or("")));
        }
        out["devices"] = status["devices"].clone();
        Ok(out)
    }
}

#[derive(Deserialize, JsonSchema)]
struct CallArgs {
    /// A driver tool from juno_tools, e.g. ui_tree, ui_act, intent, click, type_text, press_key, scroll, list_apps, open_app, close_app, play_file, list_dir, read_file, write_file, status, set_volume, notify, wait.
    tool: String,
    /// The tool's arguments (see juno_tools for each tool's schema).
    #[serde(default)]
    arguments: Option<Map<String, Value>>,
    /// The decision that lets this exact call run (from an earlier "waiting on decision" answer).
    #[serde(default)]
    decision_id: Option<String>,
}

pub struct JunoCallTool;

/// A model's arguments, without the `internal` flag only Lucina's own steps set.
fn model_args(a: Option<Map<String, Value>>) -> Value {
    let mut a = a.unwrap_or_default();
    a.remove("internal");
    Value::Object(a)
}

/// The plain (not risky) calls that still wait for the owner's yes in chat.
fn plain_confirmation(tool: &str, args: &Value) -> bool {
    let a = &args["arguments"];
    let asks = match tool {
        "delete_file" | "wifi_connect" => true,
        "write_file" => a["overwrite"] == json!(true),
        _ => false,
    };
    asks && classify(tool, a) == Class::Plain && args.get("decision_id").is_none_or(Value::is_null)
}

/// The driver tools this file already calls a look — the names its own `outcome` below lists as those
/// that "only looked at Juno". An `intent` whose name is one of these is a read the call's own arguments
/// show; any other intent runs a method whose effect the wrapper hides, so it is never taken as a read
/// (the rule `LOOK_COMMANDS` states: an effect that is unclear is not called a read).
const KNOWN_READ_TOOLS: &[&str] = &[
    "ui_tree",
    "list_apps",
    "list_dir",
    "read_file",
    "status",
    "wait",
    "notifications",
];

#[async_trait::async_trait]
impl Tool for JunoCallTool {
    fn name(&self) -> &'static str {
        "juno_call"
    }

    fn description(&self) -> &'static str {
        "One driver tool on Juno, Giuseppe's laptop (LucinaOS), with his full rights while he is signed in there. When juno_tools lists them as available, prefer ui_tree (the screen's elements) and ui_act (act on one), and intent for app actions; use click and type_text only for what those do not cover. Also its apps (list_apps, open_app, close_app, focus_app, play_file), files (list_dir, read_file, write_file, delete_file), and status and settings (status: battery, Wi-Fi, CPU, memory; set_volume, wifi_connect, notify, notifications). Coordinates are pixels of the real screen (take juno_screenshot first). Juno shows one app at a time: opening an app closes the one in front. Installs, reloads, power, wipes, the boot chain and deletes outside his home answer \"waiting on decision <id>\": once it is decided, repeat the same call with that decision_id. The firmware, the other disks and the charge limits are off limits. Deleting or overwriting a file in his home and joining a Wi-Fi network wait for his yes. This is his own laptop, not your computer sandbox."
    }

    fn parameters(&self) -> Value {
        schema_for::<CallArgs>()
    }

    fn side_effect(&self) -> SideEffect {
        SideEffect::Device
    }

    fn needs_confirmation(&self, args: &Value) -> bool {
        plain_confirmation(s(args, "tool").trim(), args)
    }

    fn time_limit(&self, args: &Value) -> Duration {
        if s(args, "tool").trim() == "wait" {
            let ms = args["arguments"]["timeout_ms"]
                .as_u64()
                .unwrap_or(WAIT_MAX_MS)
                .min(WAIT_MAX_MS);
            return Duration::from_millis(ms) + Duration::from_secs(10);
        }
        DEFAULT_LIMIT
    }

    fn summarize(&self, args: &Value) -> String {
        let empty = json!({});
        let a = args.get("arguments").unwrap_or(&empty);
        format!("juno_call {}", driver_summary(s(args, "tool").trim(), a))
    }

    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let limit = self.time_limit(&args);
        let a: CallArgs = super::args_for("juno_call", args)?;
        let tool = a.tool.trim();
        if !tool_name_ok(tool) {
            return Err(ToolError::diag(
                "INVALID_ARG_VALUE",
                format!(
                    "`tool` is not a driver tool name: {:?}",
                    tool.chars().take(80).collect::<String>()
                ),
            )
            .with_context(json!({"tool": "juno_call", "argument": "tool"}))
            .with_expected(
                "`tool`: a name juno_tools lists — lowercase letters, digits and `_`, at most 64 \
                 characters, nothing else",
            )
            .with_hint(
                "Call juno_tools first and use one of the names it lists (e.g. ui_tree, ui_act, \
                 intent, list_apps).",
            ));
        }
        let args = model_args(a.arguments);
        check_args(ctx, tool, &args)?;
        guarded(ctx, tool, args, a.decision_id.as_deref(), limit, "done").await
    }

    /// A call parked on a decision sent nothing (`{"decision_id": …}`); otherwise the driver tool
    /// named in the answer is asked in its own class: a plain one (`ui_tree`, `list_apps`,
    /// `list_dir`, `read_file`, `status`, `wait`, `notifications`, …) only looked at Juno, a risky or
    /// off-limits one moved it. An `intent` is the one call whose class the wrapper hides: it ran a
    /// driver method (`notes.create`, …) that the answer never says whether it changed anything, so it
    /// is `Unconfirmed` — an effect is never hidden — unless its own name is a read [`KNOWN_READ_TOOLS`]
    /// already knows as one, which then reads `Nothing` like the plain tools.
    fn outcome(&self, args: &Value, output: &Value) -> CallOutcome {
        if output.get("decision_id").is_some_and(|d| !d.is_null()) {
            return CallOutcome::Nothing;
        }
        let tool = output["tool"].as_str().unwrap_or_default();
        if tool.is_empty() {
            return CallOutcome::Nothing;
        }
        if tool == "intent" {
            let name = args["arguments"]["name"].as_str().unwrap_or_default();
            if KNOWN_READ_TOOLS.contains(&name) {
                return CallOutcome::Nothing;
            }
            return CallOutcome::Unconfirmed;
        }
        match classify(tool, &args["arguments"]) {
            Class::Plain => CallOutcome::Nothing,
            _ => CallOutcome::Changed,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct NoArgs {}

pub struct JunoScreenshotTool;

#[async_trait::async_trait]
impl Tool for JunoScreenshotTool {
    fn name(&self) -> &'static str {
        "juno_screenshot"
    }

    fn description(&self) -> &'static str {
        "What is on Juno's screen now (Giuseppe's laptop): the app in front and the screen size as text; the picture itself is shown to Giuseppe with your reply. Take one before clicking on the laptop; when juno_tools lists ui_tree as available, that reads the screen's elements instead."
    }

    fn parameters(&self) -> Value {
        schema_for::<NoArgs>()
    }

    fn side_effect(&self) -> SideEffect {
        SideEffect::Device
    }

    /// Reading the laptop's screen changes nothing on it.
    fn outcome(&self, _: &Value, _: &Value) -> CallOutcome {
        CallOutcome::Nothing
    }

    fn summarize(&self, _args: &Value) -> String {
        "juno_screenshot".into()
    }

    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let _: NoArgs = super::args_for("juno_screenshot", args)?;
        let r = run(ctx, "screenshot", json!({}), DEFAULT_LIMIT).await?;
        Ok(answer(ctx, "screenshot", &r, "No screen description.", &[]))
    }
}

#[derive(Deserialize, JsonSchema)]
struct BashArgs {
    /// One shell command (`/bin/sh -c`) on the laptop, in Giuseppe's home folder.
    command: String,
    /// Seconds before the command is stopped (1-110, default 110).
    #[serde(default)]
    timeout_seconds: Option<u64>,
    /// The decision that lets this exact command run (from an earlier "waiting on decision" answer).
    #[serde(default)]
    decision_id: Option<String>,
}

pub struct JunoBashTool;

/// `timeout_seconds` clamped to 1..=110 (none: 110).
fn bash_secs(v: Option<u64>) -> u64 {
    v.unwrap_or(BASH_MAX_SECS).clamp(1, BASH_MAX_SECS)
}

#[async_trait::async_trait]
impl Tool for JunoBashTool {
    fn name(&self) -> &'static str {
        "juno_bash"
    }

    fn description(&self) -> &'static str {
        "One shell command on Juno, Giuseppe's laptop (LucinaOS), in his home folder, with his full rights while he is signed in there; output is capped. For quick checks and file work the driver tools do not cover. A command that touches the boot chain, formats or images a disk, or deletes outside his home answers \"waiting on decision <id>\": once it is decided, run the same command again with that decision_id. The firmware, the other disks and the charge limits are off limits. This is his own laptop, not your computer sandbox."
    }

    fn parameters(&self) -> Value {
        schema_for::<BashArgs>()
    }

    fn side_effect(&self) -> SideEffect {
        SideEffect::Device
    }

    /// A command parked on a decision ran nothing. Of the rest the command's own words decide: one
    /// made only of looking programs left the laptop as it was; anything else ran on it.
    fn outcome(&self, args: &Value, output: &Value) -> CallOutcome {
        if output.get("decision_id").is_some_and(|d| !d.is_null()) {
            return CallOutcome::Nothing;
        }
        if looks_only_command(args["command"].as_str().unwrap_or_default()) {
            CallOutcome::Nothing
        } else {
            CallOutcome::Changed
        }
    }

    fn time_limit(&self, args: &Value) -> Duration {
        Duration::from_secs(bash_secs(args["timeout_seconds"].as_u64()) + 10)
    }

    fn summarize(&self, args: &Value) -> String {
        format!("juno_{}", driver_summary("bash", args))
    }

    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let limit = self.time_limit(&args);
        let a: BashArgs = super::args_for("juno_bash", args)?;
        let secs = bash_secs(a.timeout_seconds);
        let cmd = a.command.trim();
        if cmd.is_empty() {
            return Err(ToolError::diag(
                "MISSING_REQUIRED_ARG",
                "juno_bash needs `command`: the shell command to run on Juno",
            )
            .with_context(json!({"tool": "juno_bash", "argument": "command"}))
            .with_expected("`command`: one shell command, 1-8000 bytes")
            .with_hint(
                "Reissue juno_bash with `command` set, or use juno_call with a driver tool \
                 (list_dir, read_file) for what a file tool does better.",
            ));
        }
        if cmd.len() > 8000 {
            return Err(ToolError::diag(
                "INVALID_ARG_VALUE",
                format!(
                    "`command` is {} bytes; juno_bash takes at most 8000",
                    cmd.len()
                ),
            )
            .with_context(json!({"tool": "juno_bash", "argument": "command"}))
            .with_expected("`command`: one shell command, 1-8000 bytes")
            .with_hint(
                "Split it into shorter calls, or write the script with juno_call's write_file and \
                 run that file.",
            ));
        }
        guarded(
            ctx,
            "bash",
            json!({"command": cmd, "timeoutSecs": secs}),
            a.decision_id.as_deref(),
            limit,
            "",
        )
        .await
    }
}

#[derive(Deserialize, JsonSchema)]
struct EventsArgs {
    /// Only events after this `seq` (from an earlier juno_events answer).
    #[serde(default)]
    since: Option<u64>,
    /// Only this kind, e.g. `app.focused`, or a family such as `media`.
    #[serde(default)]
    kind: Option<String>,
    /// Only events of this app.
    #[serde(default)]
    app: Option<String>,
    /// At most this many, newest last (1-100, default 20).
    #[serde(default)]
    max: Option<usize>,
}

pub struct JunoEventsTool;

#[async_trait::async_trait]
impl Tool for JunoEventsTool {
    fn name(&self) -> &'static str {
        "juno_events"
    }

    fn description(&self) -> &'static str {
        "What happened on Juno, Giuseppe's laptop, as it reported it: apps coming to the front, media starting and ending, power and network changes (the last 500 per laptop). Filter by kind (app.focused, media, power, net), app, or since a seq."
    }

    fn parameters(&self) -> Value {
        schema_for::<EventsArgs>()
    }

    fn side_effect(&self) -> SideEffect {
        SideEffect::Device
    }

    /// The event log is read, never written, from here.
    fn outcome(&self, _: &Value, _: &Value) -> CallOutcome {
        CallOutcome::Nothing
    }

    fn summarize(&self, args: &Value) -> String {
        match s(args, "kind").trim() {
            "" => "juno_events".into(),
            k => format!("juno_events {}", k.chars().take(64).collect::<String>()),
        }
    }

    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        if ctx.origin != Origin::Owner {
            return Err(ToolError::diag(
                "PERMISSION_DENIED",
                "Juno's events are for the owner's own turns",
            )
            .with_context(json!({"tool": "juno_events", "origin": format!("{:?}", ctx.origin)}))
            .with_expected("a turn of Giuseppe's own chat: what happened on his laptop is not read out of a session")
            .with_hint("Ask Giuseppe in his own chat, or work from what he tells you."));
        }
        let a: EventsArgs = super::args_for("juno_events", args)?;
        let short = |v: Option<String>| {
            v.map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .map(|t| t.chars().take(64).collect::<String>())
        };
        let q = EventQuery {
            since: a.since,
            kind: short(a.kind),
            app: short(a.app),
            max: a.max.unwrap_or(20).clamp(1, 100),
        };
        let device = device_of_session(&ctx.session_id);
        let mut out = link(ctx)?.events(device.as_deref(), &q);
        clean_json(&mut out);
        Ok(json!({"tool": "events", "events": out["events"], "lost": out["lost"]}))
    }
}

/// LucinaNet's tool, in [`NAMES`].
pub const BROWSER: &str = "juno_browser";

/// The authority of a url's text after its scheme: up to the first of `/ \ ? #` (a browser reads a
/// backslash like a slash). `web_url`, `url_for_log` and `private_host` all use this, so the host
/// that is checked is the host that is logged.
fn authority_of(rest: &str) -> &str {
    rest.split(['/', '\\', '?', '#']).next().unwrap_or("")
}

/// `url` when it is an http or https page address: no spaces or control
/// characters, a host, at most 2048 bytes.
pub fn web_url(url: &str) -> Option<String> {
    let u = url.trim();
    if u.is_empty() || u.len() > 2048 || u.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let lower = u.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let host = authority_of(rest).rsplit('@').next().unwrap_or("");
    (!host.is_empty()).then(|| u.to_owned())
}

/// A page address as it may be logged: host and path, without the scheme,
/// credentials, query string and fragment.
pub fn url_for_log(url: &str) -> String {
    let u = url.trim();
    let u = u.split_once("://").map_or(u, |(_, rest)| rest);
    let u = u.split(['?', '#']).next().unwrap_or("");
    let authority = authority_of(u);
    let path = &u[authority.len()..];
    let host = authority.rsplit('@').next().unwrap_or("").to_lowercase();
    format!("{host}{path}").chars().take(120).collect()
}

/// The device's refusal of `open`'s navigation because the app in front is not a browser: only
/// the specific answers (no socket, no tree, not a browser), and the shell's answer that it has no
/// page ops (its request type does not know `navigate`, `wait` or `tabs`). A plain bad request is
/// some other fault and does not open another app.
fn not_a_browser(error: &str) -> bool {
    let e = error.to_lowercase();
    [
        "no socket",
        "no tree",
        "not a browser",
        "unknown variant `navigate`",
        "unknown variant `wait`",
        "unknown variant `tabs`",
    ]
    .iter()
    .any(|m| e.contains(m))
}

/// The device's refusal of `set_value` on a password, one-time-code or card field.
fn secret_refused(error: &str) -> bool {
    let e = error.to_lowercase();
    // Not "set_value": the guard's own errors name the call as `ui_act <id> set_value (N chars)`.
    [
        "secret",
        "password",
        "one-time",
        "card field",
        "setvalue",
        "cannot set",
        "not settable",
    ]
    .iter()
    .any(|m| e.contains(m))
}

/// The answer to a `type` into a secret field.
const SECRET_FIELD: &str = "That is a password or secret field: Lucina's own secrets are filled through her secret keeper, never typed by the model.";

/// A typed value of fewer characters than this is NOT scrubbed from a device's echo: replacing a
/// one- or two-character string would garble every text that happens to contain it, and such a
/// value says nothing a reader could use.
const MIN_SCRUBBED: usize = 3;

/// Is `url` an address LucinaNet may not open from an MCP turn? A whitelist, not a URL parser:
/// - Refused when the authority (the text between the scheme and the first of `/ ? #`) holds
///   anything but ASCII letters, digits and `. - : [ ] @ _`: a backslash, `%`, any non-ASCII
///   character (fullwidth digits, the ideographic full stop). An IDN host must come as punycode
///   (`xn--`); a `\` later in the path is fine.
/// - Refused when the host is `localhost`, or ends in `.localhost`, `.local` or `.internal`.
/// - Refused for an IPv4 literal read the way `inet_aton` does (dotted, one number, hex or octal
///   parts) in 0.0.0.0/8, 10/8, 100.64/10, 127/8, 169.254/16, 172.16/12 or 192.168/16.
/// - Refused for an IPv6 literal that is loopback, unspecified, ULA (fc00::/7) or link-local
///   (fe80::/10), or whose `Ipv6Addr::to_ipv4` (IPv4-compatible and IPv4-mapped forms) is one of
///   those IPv4 ranges.
///
/// Not covered: a name that resolves to a private address, a redirect to one, and a dotless name.
/// Owner turns do not call this.
pub fn private_host(url: &str) -> bool {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if !authority
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']' | '@' | '_'))
    {
        return true;
    }
    let hostport = authority.rsplit('@').next().unwrap_or("");
    let host = match hostport.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or("").to_owned(),
        None => hostport.split(':').next().unwrap_or("").to_owned(),
    };
    let host = host.trim_end_matches('.').to_lowercase();
    if host.is_empty() {
        return false;
    }
    if host == "localhost"
        || [".localhost", ".local", ".internal"]
            .iter()
            .any(|s| host.ends_with(s))
    {
        return true;
    }
    if let Ok(v6) = host.parse::<std::net::Ipv6Addr>() {
        let seg = v6.segments();
        return v6.is_loopback()
            || v6.is_unspecified()
            || seg[0] & 0xfe00 == 0xfc00
            || seg[0] & 0xffc0 == 0xfe80
            || v6.to_ipv4().is_some_and(|v4| private_v4(v4.octets()));
    }
    inet_aton(&host).is_some_and(|n| private_v4(n.to_be_bytes()))
}

fn private_v4(o: [u8; 4]) -> bool {
    o[0] == 0
        || o[0] == 10
        || o[0] == 127
        || (o[0] == 100 && (64..=127).contains(&o[1]))
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
}

/// An IPv4 literal the way `inet_aton` (and so a browser) reads it: 1 to 4 parts, each decimal,
/// `0x` hex or leading-zero octal, the last one filling the remaining bytes.
fn inet_aton(host: &str) -> Option<u32> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut nums = Vec::new();
    for p in &parts {
        let n = if let Some(h) = p.strip_prefix("0x") {
            u64::from_str_radix(h, 16).ok()?
        } else if p.len() > 1 && p.starts_with('0') {
            u64::from_str_radix(&p[1..], 8).ok()?
        } else if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) {
            p.parse().ok()?
        } else {
            return None;
        };
        nums.push(n);
    }
    let (last, head) = nums.split_last()?;
    let room = 1u64 << (8 * (5 - nums.len()));
    if *last >= room || head.iter().any(|n| *n > 255) {
        return None;
    }
    let mut ip = *last;
    for (i, n) in head.iter().enumerate() {
        ip |= n << (8 * (3 - i));
    }
    u32::try_from(ip).ok()
}

/// The refusal of an MCP `open` of a private address.
const PRIVATE_HOST: &str = "LucinaNet does not open addresses on the laptop itself or on a local or private network (loopback, 10.x, 172.16-31.x, 192.168.x, link-local, .local, .internal) when asked through Lucina MCP; nothing was sent.";

/// In `t`, a query string or fragment right after `base` (the url up to its `?`/`#`) is cut, up to
/// the next space or quote: the text may have been redacted since it was echoed, so the whole url
/// no longer matches.
fn cut_query_after(t: &mut String, base: &str) {
    if base.is_empty() {
        return;
    }
    let mut from = 0;
    while let Some(i) = t[from..].find(base) {
        let end = from + i + base.len();
        if t[end..].starts_with(['?', '#']) {
            let stop = t[end..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '>' | ','))
                .map_or(t.len(), |s| end + s);
            t.replace_range(end..stop, "");
        }
        from = end;
    }
}

/// `url`'s query string and fragment, and `url` itself, in `v`'s strings become the url's host and
/// path (a device error or a page title may echo what was loaded).
fn scrub_url(v: &mut Value, url: &str) {
    if url.trim().is_empty() {
        return;
    }
    let shown = url_for_log(url);
    let tail = url.find(['?', '#']).map(|i| &url[i..]);
    match v {
        Value::String(t) => {
            if t.contains(url) {
                *t = t.replace(url, &shown);
            }
            let base = url.split(['?', '#']).next().unwrap_or(url);
            cut_query_after(t, base);
            if let Some(tail) = tail.filter(|q| q.len() > 1) {
                if t.contains(tail) {
                    *t = t.replace(tail, "");
                }
                // The query without its `?`, as an error may quote it bare.
                let bare = &tail[1..];
                if bare.chars().count() >= MIN_SCRUBBED && t.contains(bare) {
                    *t = t.replace(bare, "");
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| scrub_url(x, url)),
        Value::Object(m) => m.values_mut().for_each(|x| scrub_url(x, url)),
        _ => {}
    }
}

/// Every occurrence of `value` in the strings of `v` becomes `(N chars)`.
fn scrub(v: &mut Value, value: &str) {
    if value.chars().count() < MIN_SCRUBBED {
        return;
    }
    match v {
        Value::String(t) => {
            if t.contains(value) {
                *t = t.replace(value, &format!("({} chars)", value.chars().count()));
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| scrub(x, value)),
        Value::Object(m) => m.values_mut().for_each(|x| scrub(x, value)),
        _ => {}
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum BrowserOp {
    Open,
    Read,
    Find,
    Click,
    Type,
    Wait,
}

#[derive(Deserialize, JsonSchema)]
struct BrowserArgs {
    /// open: load `url` (opens LucinaNet first when it is not in front); read: the page's accessibility tree; find: nodes of the page matching `query`; click: click element `id`; type: put `value` into the field `id`; wait: until `for`.
    op: BrowserOp,
    /// open: the page address, http or https.
    #[serde(default)]
    url: Option<String>,
    /// find: the words to look for in names and labels.
    #[serde(default)]
    query: Option<String>,
    /// find: only nodes with this role (button, link, textbox, …).
    #[serde(default)]
    role: Option<String>,
    /// find: at most this many nodes (1-50).
    #[serde(default)]
    limit: Option<u32>,
    /// click, type: the element id from read or find.
    #[serde(default)]
    id: Option<String>,
    /// type: the text for the field. wait with `for` text: the text to wait for.
    #[serde(default)]
    value: Option<String>,
    /// click, type: the `version` of the tree the id came from; when absent, the tool reads the tree first and uses its version.
    #[serde(default)]
    version: Option<String>,
    /// wait: `load`, `idle` or `text`.
    #[serde(default, rename = "for")]
    wait_for: Option<String>,
    /// wait: at most this many milliseconds (default and cap 60000).
    #[serde(default)]
    timeout_ms: Option<u64>,
    /// The decision that lets this exact call run (from an earlier "waiting on decision" answer).
    #[serde(default)]
    decision_id: Option<String>,
}

/// LucinaNet, Lucina's own browser on Juno.
///
/// What is and is not kept out: a typed `value` is written as `(N chars)` in the summary, the audit
/// line, the timeline record, the carried loop and the loop guard's repeat text, and is scrubbed
/// from the call's own answer or error ([`MIN_SCRUBBED`]); a url shows as host and path. The
/// page is not scrubbed: reading it back (`read`, `find`) may show a non-secret field's typed
/// value (an email field, say). That is expected. Password, one-time-code and card fields come
/// back from the device without a value and are never typed by the model.
///
/// Open points: on the MCP browser-only loop `open` checks only the literal host ([`private_host`]);
/// a name that resolves to a private address (DNS rebinding), a redirect to one, and a dotless
/// name such as `http://printer/` are not caught.
pub struct JunoBrowserTool;

fn needed<'a>(v: &'a Option<String>, what: &str) -> Result<&'a str, ToolError> {
    v.as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            let hint = match what {
                "id" => "Call juno_browser with op \"read\" (or op \"find\", query) and pass the \
                         element `id` from that tree."
                    .to_owned(),
                "url" => "Call juno_browser with op \"open\" and `url` set to the http or https \
                          address to load."
                    .to_owned(),
                "query" => "Call juno_browser with op \"find\" and `query` set to the words to \
                            look for in the page."
                    .to_owned(),
                "for" => "Call juno_browser with op \"wait\" and `for` set to load, idle or text."
                    .to_owned(),
                "value" => "Call juno_browser with op \"type\" and `value` set to the text for \
                            that field."
                    .to_owned(),
                _ => format!("Reissue juno_browser with `{what}` set."),
            };
            ToolError::diag(
                "MISSING_REQUIRED_ARG",
                format!("juno_browser needs `{what}` for this op"),
            )
            .with_context(json!({"tool": BROWSER, "argument": what}))
            .with_expected(format!(
                "`{what}`: what this op works on, with something in it"
            ))
            .with_hint(hint)
        })
}

#[async_trait::async_trait]
impl Tool for JunoBrowserTool {
    fn name(&self) -> &'static str {
        BROWSER
    }

    fn description(&self) -> &'static str {
        "LucinaNet is Lucina's OWN browser on Juno (the laptop), signed in to HER accounts, not Giuseppe's. Use it when asked to open, read or use a web page \"on Juno\", \"in LucinaNet\" or \"in your browser\". Open the page first (op open, url), then read it (op read: the page's elements) or find an element (op find, query), then click or type by element id from the tree (op click; op type with id and value); op wait waits for load, idle or some text. A password, one-time-code or card field is never typed by you. A control that sends, pays, deletes or signs out answers \"waiting on decision <id>\": once it is decided, repeat the same call with that decision_id."
    }

    fn parameters(&self) -> Value {
        schema_for::<BrowserArgs>()
    }

    fn side_effect(&self) -> SideEffect {
        SideEffect::Device
    }

    /// `read`, `find` and `wait` ask the page what it shows. A control that needs his yes answers
    /// with a `decision_id` and sent nothing, and a secret field is refused in the answer, which
    /// names this tool instead of the device tool it would have called. The rest moved the page.
    fn outcome(&self, args: &Value, output: &Value) -> CallOutcome {
        if matches!(
            args.get("op").and_then(Value::as_str),
            Some("read") | Some("find") | Some("wait")
        ) || output.get("decision_id").is_some_and(|d| !d.is_null())
            || output["tool"].as_str() == Some(BROWSER)
        {
            CallOutcome::Nothing
        } else {
            CallOutcome::Changed
        }
    }

    fn time_limit(&self, args: &Value) -> Duration {
        if s(args, "op") == "wait" {
            let ms = args["timeout_ms"]
                .as_u64()
                .unwrap_or(WAIT_MAX_MS)
                .min(WAIT_MAX_MS);
            return Duration::from_millis(ms) + Duration::from_secs(10);
        }
        DEFAULT_LIMIT
    }

    /// Never the typed `value` (only its length) and never a url's query string.
    fn summarize(&self, args: &Value) -> String {
        let short = |k: &str| s(args, k).trim().chars().take(60).collect::<String>();
        let with = |op: &str, k: &str| {
            format!("juno_browser {op} {}", short(k))
                .trim_end()
                .to_owned()
        };
        match s(args, "op") {
            "open" => format!("juno_browser open {}", url_for_log(s(args, "url"))),
            "read" => "juno_browser read".into(),
            "find" => with("find", "query"),
            "click" => with("click", "id"),
            "type" => format!(
                "juno_browser type {} ({} chars)",
                short("id"),
                chars(&args["value"])
            ),
            "wait" => with("wait", "for"),
            _ => "juno_browser".into(),
        }
    }

    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let limit = self.time_limit(&args);
        let a: BrowserArgs = super::args_for(BROWSER, args)?;
        scrub_result(&a, dispatch(&a, ctx, limit).await)
    }
}

/// `a`'s op as device calls, all through [`guarded`].
async fn dispatch(a: &BrowserArgs, ctx: &Ctx, limit: Duration) -> ToolResult {
    let decision = a.decision_id.as_deref();
    match a.op {
        BrowserOp::Open => {
            let url = needed(&a.url, "url")?.to_owned();
            let url = web_url(&url).ok_or_else(|| {
                ToolError::diag(
                    "INVALID_ARG_VALUE",
                    "`url` must be an http or https page address; nothing was sent",
                )
                .with_context(json!({"tool": BROWSER, "argument": "url", "op": "open"}))
                .with_expected(
                    "`url`: a page address starting with http:// or https://, with a host, no \
                     spaces, no local file or javascript: address",
                )
                .with_hint(
                    "Call juno_browser with op \"open\" and `url` set to the full address, scheme \
                     included (https://example.com/…).",
                )
            })?;
            // The MCP browser-only loop (origin Mcp) stays off the laptop's own and local
            // networks; the owner's turns open any http or https host.
            if ctx.origin == Origin::Mcp && private_host(&url) {
                return Err(ToolError::diag("PERMISSION_DENIED", PRIVATE_HOST)
                    .with_context(json!({"tool": BROWSER, "op": "open", "origin": "mcp"}))
                    .with_expected(
                        "a public address: through Lucina MCP LucinaNet stays off the laptop \
                         itself, the local network and private ranges",
                    )
                    .with_hint(
                        "Open a public page instead, or ask Giuseppe to request the local page in \
                         his own chat.",
                    ));
            }
            let go = json!({"url": url});
            match guarded(
                ctx,
                "browser_navigate",
                go.clone(),
                decision,
                limit,
                "opened",
            )
            .await
            {
                Err(e) if not_a_browser(&e.0) => {
                    guarded(ctx, "open_app", json!({"id": "net"}), None, limit, "opened").await?;
                    guarded(ctx, "browser_navigate", go, decision, limit, "opened").await
                }
                r => r,
            }
        }
        BrowserOp::Read => guarded(ctx, "ui_tree", json!({}), decision, limit, "empty page").await,
        BrowserOp::Find => {
            let mut f = json!({"query": needed(&a.query, "query")?});
            if let Some(role) = a.role.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                f["role"] = json!(role);
            }
            if let Some(n) = a.limit {
                f["limit"] = json!(n.clamp(1, 50));
            }
            guarded(ctx, "ui_find", f, decision, limit, "nothing found").await
        }
        BrowserOp::Click => {
            let id = needed(&a.id, "id")?;
            let version = tree_version(a, ctx, limit).await?;
            let act = json!({"id": id, "action": "click", "version": version});
            guarded(ctx, "ui_act", act, decision, limit, "done").await
        }
        BrowserOp::Type => {
            let id = needed(&a.id, "id")?;
            let value = a.value.as_deref().ok_or_else(|| {
                ToolError::diag(
                    "MISSING_REQUIRED_ARG",
                    "juno_browser op \"type\" needs `value`: the text to put in the field",
                )
                .with_context(json!({"tool": BROWSER, "argument": "value", "op": "type"}))
                .with_expected(
                    "`value`: the text for the field (an empty field is what clearing one takes)",
                )
                .with_hint(
                    "Reissue juno_browser with op \"type\", the `id` from op \"read\", and `value` \
                     set — never for a password, one-time-code or card field.",
                )
            })?;
            let version = tree_version(a, ctx, limit).await?;
            let act = json!({"id": id, "action": "set_value", "value": value, "version": version});
            let secret = || Ok(json!({"tool": BROWSER, "text": SECRET_FIELD}));
            match guarded(ctx, "ui_act", act, decision, limit, "done").await {
                Err(e) if secret_refused(&e.0) => secret(),
                Err(e) => Err(e),
                Ok(r) if r["secret"] == json!(true) || r["node"]["secret"] == json!(true) => {
                    secret()
                }
                Ok(r) => Ok(r),
            }
        }
        BrowserOp::Wait => {
            let on = needed(&a.wait_for, "for")?;
            if !matches!(on, "load" | "idle" | "text") {
                return Err(ToolError::diag(
                    "INVALID_ARG_VALUE",
                    format!("`for` is not one of the things op \"wait\" waits for: {on:?}"),
                )
                .with_context(json!({"tool": BROWSER, "argument": "for", "op": "wait"}))
                .with_expected("`for`: `load`, `idle` or `text` (`text` also needs `value`)")
                .with_hint(
                    "Call juno_browser with op \"wait\" and `for` set to one of those three words.",
                ));
            }
            let mut w = json!({"for": on});
            if on == "text" {
                w["value"] = json!(needed(&a.value, "value")?);
            }
            if let Some(ms) = a.timeout_ms {
                w["timeout_ms"] = json!(ms.min(WAIT_MAX_MS));
            }
            guarded(ctx, "browser_wait", w, decision, limit, "done").await
        }
    }
}

/// The tree version for a click or type: the given one, else the version of a fresh `ui_tree`
/// (its answer is not returned). Without one, nothing is sent. The read carries no decision id:
/// a decision is for the exact act, not for the read before it.
async fn tree_version(a: &BrowserArgs, ctx: &Ctx, limit: Duration) -> Result<String, ToolError> {
    if let Some(v) = a
        .version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        return Ok(v.to_owned());
    }
    let tree = guarded(ctx, "ui_tree", json!({}), None, limit, "empty page").await?;
    match tree["version"].as_str().filter(|v| !v.is_empty()) {
        Some(v) => Ok(v.to_owned()),
        None => Err(ToolError::diag(
            "PRECONDITION_FAILED",
            "the page's tree came back without a version, so nothing was sent",
        )
        .with_context(json!({"tool": BROWSER}))
        .with_expected(
            "a `version` with the tree: an act is only sent against the tree it was read from",
        )
        .with_hint(
            "Call juno_browser with op \"read\", take the `version` and the element `id` from that \
             answer, and make the click or type again with both.",
        )),
    }
}

/// What the model gets of any op's outcome, error or answer: the call's own typed value and the
/// url's query string and fragment are taken out of every string (a device may echo either).
fn scrub_result(a: &BrowserArgs, r: ToolResult) -> ToolResult {
    let strip = |v: &mut Value| {
        // The model's own text: a typed value, or the text it waits for.
        let own = match a.op {
            BrowserOp::Type => a.value.as_deref(),
            BrowserOp::Wait if a.wait_for.as_deref() == Some("text") => a.value.as_deref(),
            _ => None,
        };
        if let Some(value) = own {
            scrub(v, value);
        }
        if let Some(url) = a.url.as_deref() {
            scrub_url(v, url);
        }
    };
    match r {
        Ok(mut v) => {
            strip(&mut v);
            Ok(v)
        }
        Err(e) => {
            let mut t = Value::String(e.0);
            strip(&mut t);
            Err(ToolError::new(t.as_str().unwrap_or_default()))
        }
    }
}

/// The six tools, for the server's owner registry.
pub fn all() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(JunoToolsTool),
        Arc::new(JunoCallTool),
        Arc::new(JunoScreenshotTool),
        Arc::new(JunoBashTool),
        Arc::new(JunoEventsTool),
        Arc::new(JunoBrowserTool),
    ]
}

/// Their names.
pub const NAMES: &[&str] = &[
    "juno_tools",
    "juno_call",
    "juno_screenshot",
    "juno_bash",
    "juno_events",
    "juno_browser",
];

#[cfg(test)]
mod tests {
    use super::*;

    /// One recorded call: device, tool, arguments, timeout, options.
    type Sent = (Option<String>, String, Value, Duration, CallOpts);

    /// Records each call and answers with `reply` (or `fail`); decisions are
    /// filed as `dc-000000000001`… and `go` holds the hashes decided "Go".
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<Sent>>,
        reply: Mutex<Value>,
        fail: Mutex<Option<String>>,
        /// Tool → its error, before `fail`.
        fail_tool: Mutex<HashMap<String, String>>,
        asked: Mutex<Vec<Ask>>,
        go: Mutex<Vec<(String, String)>>,
    }

    #[async_trait::async_trait]
    impl JunoLink for Fake {
        async fn call(
            &self,
            device: Option<String>,
            tool: &str,
            args: Value,
            timeout: Duration,
            opts: &CallOpts,
        ) -> Result<Value, String> {
            self.calls
                .lock()
                .unwrap()
                .push((device, tool.to_owned(), args, timeout, opts.clone()));
            if let Some(e) = self.fail_tool.lock().unwrap().get(tool) {
                return Err(e.clone());
            }
            match self.fail.lock().unwrap().clone() {
                Some(e) => Err(e),
                None => Ok(self.reply.lock().unwrap().clone()),
            }
        }
        fn status(&self) -> Value {
            json!({"devices": [{"id": "dev1", "name": "Juno", "connected": true, "lastSeenSecs": 3, "newEvents": 4}]})
        }
        async fn ask(&self, ask: Ask) -> Result<String, String> {
            let mut asked = self.asked.lock().unwrap();
            asked.push(ask);
            Ok(format!("dc-{:012}", asked.len()))
        }
        fn decided(&self, id: &str, hash: &str) -> Result<(), String> {
            let go = self.go.lock().unwrap();
            if go.iter().any(|(i, h)| i == id && h == hash) {
                Ok(())
            } else {
                Err("not decided Go for this call".into())
            }
        }
        fn events(&self, _device: Option<&str>, q: &EventQuery) -> Value {
            json!({"events": [{"seq": 1, "kind": q.kind.clone().unwrap_or_default(), "subject": "Your verification code is 482913"}], "lost": 0})
        }
    }

    fn ctx(fake: &Arc<Fake>, session: &str) -> Ctx {
        let mut env = crate::ToolEnv::new(std::env::temp_dir(), chrono_tz::Europe::Copenhagen);
        env.juno = Some(fake.clone());
        Ctx::new(Arc::new(env), "ios", session)
    }

    fn fake(reply: Value) -> Arc<Fake> {
        let f = Arc::new(Fake::default());
        *f.reply.lock().unwrap() = reply;
        f
    }

    #[test]
    fn juno_device_comes_from_the_session() {
        assert_eq!(
            device_of_session("secretary_juno-3f2a-9c").as_deref(),
            Some("3f2a-9c")
        );
        assert_eq!(device_of_session("juno-abc_1").as_deref(), Some("abc_1"));
        assert_eq!(device_of_session("secretary_ios-1"), None);
        assert_eq!(device_of_session("secretary_juno-"), None);
        assert_eq!(device_of_session("secretary_mcp-claude-juno-x"), None);
        assert_eq!(device_of_session("juno"), None);
        assert_eq!(device_of_session("juno-a b"), None);
    }

    #[test]
    fn juno_confirmation_rules() {
        let c = |v: Value| JunoCallTool.needs_confirmation(&v);
        assert!(c(
            json!({"tool": "delete_file", "arguments": {"path": "/data/home/a"}})
        ));
        assert!(c(
            json!({"tool": "wifi_connect", "arguments": {"ssid": "Home"}})
        ));
        assert!(c(
            json!({"tool": "write_file", "arguments": {"path": "a", "text": "x", "overwrite": true}})
        ));
        assert!(!c(
            json!({"tool": "write_file", "arguments": {"path": "a", "text": "x"}})
        ));
        assert!(!c(
            json!({"tool": "write_file", "arguments": {"path": "a", "text": "x", "overwrite": false}})
        ));
        assert!(!c(
            json!({"tool": "open_app", "arguments": {"id": "gallery"}})
        ));
        assert!(!c(
            json!({"tool": "delete_file", "arguments": {"path": "/data/home/a"}, "decision_id": "dc-000000000001"})
        ));
        assert!(!JunoBashTool.needs_confirmation(&json!({"command": "ls"})));
        assert!(!JunoScreenshotTool.needs_confirmation(&json!({})));
    }

    #[test]
    fn juno_off_limits_are_named() {
        let off = |tool: &str, a: Value| off_limits(tool, &a).is_some();
        for cmd in [
            "dd if=/dev/zero of=/dev/ufs0lun3",
            "cat /dev/ufs0lun1 > x",
            "ls /dev/disk/by-path/platform-ufs-lun4",
            "cp x /lib/firmware/qcom/sc7180/modem.mbn",
            "dd if=x of=/dev/disk/by-partlabel/modem",
            "cat /dev/disk/by-partlabel/fsg",
            "dd if=/dev/disk/by-partlabel/modemst1 of=m",
            "echo 500000 > /sys/class/power_supply/battery/constant_charge_current",
            "echo 1 > /sys/class/power_supply/usb/input_current_limit",
            "sudo lucina-charge set 80",
            "lucina-charge limit 60",
            "x && lucina-charge limit_current 1",
        ] {
            assert!(off("bash", json!({"command": cmd})), "{cmd}");
        }
        assert!(off(
            "write_file",
            json!({"path": "/lib/firmware/qcom/a", "text": "x"})
        ));
        assert!(off(
            "delete_file",
            json!({"path": "/vendor/firmware/wlan/bdwlan.bin"})
        ));
        for cmd in [
            "ls /data/home",
            "cat /dev/ufs0lun0 | head -c 1",
            "lucina-charge status",
            "ls /dev/ufs0lun10",
            "echo modem is fine",
            "grep fsgx log",
        ] {
            assert!(!off("bash", json!({"command": cmd})), "{cmd}");
        }
        // Reading a limit is not a write.
        assert!(!off(
            "read_file",
            json!({"path": "/sys/class/power_supply/battery/constant_charge_current"})
        ));
        assert!(!off("status", json!({})));
    }

    #[test]
    fn juno_risky_steps_are_classified() {
        let risky_ = |tool: &str, a: Value| risky(tool, &a).is_some();
        for tool in [
            "generation_install",
            "reload",
            "reboot",
            "poweroff",
            "wipe",
            "wipe_data",
            "format_disk",
        ] {
            assert!(risky_(tool, json!({})), "{tool}");
        }
        for cmd in [
            "rm -rf /boot/loader",
            "cp k /boot/efi/EFI/x",
            "mount /dev/disk/by-partlabel/esp /mnt",
            "rm -rf /data/lucina/apps/gallery",
            "dd if=img of=/dev/ufs0lun0",
            "dd if=a.img of=b.img",
            "sudo lucina-install-disk",
            "lucina-data clean",
            "mkfs.ext4 /dev/sdb1",
            "echo quiet > /etc/kernel/cmdline",
            "rm /etc/hosts",
            "cd /tmp && sudo rm -r /var/lib/x",
            "rm ../../etc/x",
        ] {
            assert!(risky_("bash", json!({"command": cmd})), "{cmd}");
        }
        for cmd in [
            "ls -la",
            "rm /data/home/a.txt",
            "rm -rf ~/tmp",
            "rm notes.txt",
            "cat /proc/meminfo",
            "cp a /tmp/b",
        ] {
            assert!(!risky_("bash", json!({"command": cmd})), "{cmd}");
        }
        assert!(risky_("delete_file", json!({"path": "/etc/passwd"})));
        assert!(risky_(
            "delete_file",
            json!({"path": "/data/home/../lucina/x"})
        ));
        assert!(risky_("delete_file", json!({"path": "/data/home"})));
        assert!(!risky_(
            "delete_file",
            json!({"path": "/data/home/Downloads/a.pdf"})
        ));
        assert!(!risky_("delete_file", json!({"path": "Downloads/a.pdf"})));
        assert!(risky_(
            "write_file",
            json!({"path": "/boot/loader/entries/x.conf", "text": "x"})
        ));
        assert!(!risky_(
            "write_file",
            json!({"path": "/data/home/a", "text": "x"})
        ));
        // Other tools are not read for paths: their own class comes from the device.
        assert!(!risky_("open_app", json!({"id": "boot"})));
        assert_eq!(
            classify("bash", &json!({"command": "dd if=x of=/dev/ufs0lun2"})),
            Class::OffLimits("the laptop's boot and firmware disks (UFS LUN 1-5)")
        );
        assert_eq!(classify("status", &json!({})), Class::Plain);
    }

    #[test]
    fn juno_effects_are_ordered() {
        use CallEffect::*;
        let order = [Read, Write, Destructive, External, OwnerOnly];
        assert!(order.windows(2).all(|w| w[0] < w[1]));
        for e in order {
            assert_eq!(CallEffect::parse(e.as_str()), Some(e));
        }
        assert_eq!(CallEffect::parse("other"), None);
        assert_eq!(Write.max(Class::Risky("x").effect()), Destructive);
        assert_eq!(External.max(Class::Risky("x").effect()), External);
        assert_eq!(Read.max(Class::OffLimits("x").effect()), OwnerOnly);
        assert_eq!(Class::Plain.effect(), Read);
    }

    #[test]
    fn juno_call_hash_is_canonical() {
        // Keys sorted whatever the order they were written in.
        let a = call_hash("bash", &json!({"timeoutSecs": 5, "command": "ls"}));
        let b = call_hash("bash", &json!({"command": "ls", "timeoutSecs": 5}));
        assert_eq!(a, b);
        assert_eq!(
            serde_json::to_string(
                &json!({"tool": "bash", "args": {"timeoutSecs": 5, "command": "ls"}})
            )
            .unwrap(),
            r#"{"args":{"command":"ls","timeoutSecs":5},"tool":"bash"}"#
        );
        assert_eq!(
            a,
            "50ea942416a0a5ec43f1df6d30cb42aef59c468e61663d2e59459187894680fe"
        );
        assert_eq!(
            intent_hash("play", &json!({"path": "a.mp4"})),
            "3a711ec903a04fd76612815444c52005a6483a816bb3d2c65397dfc2181a8a4f"
        );
    }

    #[tokio::test]
    async fn juno_off_limits_are_never_sent_even_with_a_decision() {
        let f = fake(json!({"text": "ok"}));
        let args = json!({"command": "dd if=x of=/dev/ufs0lun1"});
        let hash = call_hash(
            "bash",
            &json!({"command": "dd if=x of=/dev/ufs0lun1", "timeoutSecs": 110}),
        );
        f.go.lock().unwrap().push(("dc-000000000001".into(), hash));
        let c = ctx(&f, "secretary_juno-dev1");
        let e = JunoBashTool.call(args.clone(), &c).await.unwrap_err();
        assert!(e.0.contains("off limits"), "{e}");
        let mut with = args;
        with["decision_id"] = json!("dc-000000000001");
        assert!(JunoBashTool.call(with, &c).await.is_err());
        let e = JunoCallTool
            .call(json!({"tool": "write_file", "arguments": {"path": "/lib/firmware/qcom/x", "text": "y"}}), &c)
            .await
            .unwrap_err();
        assert!(e.0.contains("off limits"), "{e}");
        assert!(f.calls.lock().unwrap().is_empty());
        assert!(f.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn juno_risky_call_waits_for_a_go_on_exactly_that_call() {
        let f = fake(json!({"text": "rebooting"}));
        let c = ctx(&f, "secretary_juno-dev1");
        let out = JunoCallTool
            .call(json!({"tool": "reboot"}), &c)
            .await
            .unwrap();
        let t = out["text"].as_str().unwrap();
        assert!(t.starts_with("waiting on decision dc-000000000001"), "{t}");
        assert!(
            f.calls.lock().unwrap().is_empty(),
            "nothing sent before the Go"
        );
        let ask = f.asked.lock().unwrap()[0].clone();
        assert_eq!(ask.summary, "Juno: reboot");
        assert_eq!(ask.hash, call_hash("reboot", &json!({})));
        assert!(ask.context.contains("cannot be undone"));
        // Not decided: refused.
        let again = json!({"tool": "reboot", "decision_id": "dc-000000000001"});
        assert!(JunoCallTool.call(again.clone(), &c).await.is_err());
        // Decided Go for another call: refused.
        f.go.lock()
            .unwrap()
            .push(("dc-000000000001".into(), call_hash("poweroff", &json!({}))));
        assert!(JunoCallTool.call(again.clone(), &c).await.is_err());
        assert!(f.calls.lock().unwrap().is_empty());
        // Go for this call: sent, with the decision.
        f.go.lock()
            .unwrap()
            .push(("dc-000000000001".into(), ask.hash.clone()));
        let out = JunoCallTool.call(again, &c).await.unwrap();
        assert_eq!(out["text"], "rebooting");
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls[0].1, "reboot");
        assert_eq!(calls[0].4.decision_id.as_deref(), Some("dc-000000000001"));
        assert!(!calls[0].4.internal);
        // A risky call never asks the chat confirmation too.
        assert!(!JunoCallTool
            .needs_confirmation(&json!({"tool": "delete_file", "arguments": {"path": "/etc/x"}})));
    }

    #[tokio::test]
    async fn juno_bash_risky_command_waits_and_runs_with_its_decision() {
        let f = fake(json!({"text": "formatted"}));
        let c = ctx(&f, "s");
        let cmd = json!({"command": "mkfs.ext4 /dev/sdb1", "timeout_seconds": 30});
        let out = JunoBashTool.call(cmd.clone(), &c).await.unwrap();
        assert!(out["text"]
            .as_str()
            .unwrap()
            .starts_with("waiting on decision"));
        let hash = f.asked.lock().unwrap()[0].hash.clone();
        assert_eq!(
            hash,
            call_hash(
                "bash",
                &json!({"command": "mkfs.ext4 /dev/sdb1", "timeoutSecs": 30})
            )
        );
        f.go.lock().unwrap().push(("dc-000000000001".into(), hash));
        let mut with = cmd;
        with["decision_id"] = json!("dc-000000000001");
        assert_eq!(
            JunoBashTool.call(with, &c).await.unwrap()["text"],
            "formatted"
        );
        assert_eq!(f.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn juno_device_needs_decision_is_filed_with_its_hash() {
        let f = fake(json!({"needs_decision": true, "effect": "external", "call_hash": "abc123"}));
        let c = ctx(&f, "secretary_juno-dev1");
        let call = json!({"tool": "intent", "arguments": {"name": "send_mail", "args": {}}});
        let out = JunoCallTool.call(call.clone(), &c).await.unwrap();
        assert!(out["text"]
            .as_str()
            .unwrap()
            .starts_with("waiting on decision dc-000000000001"));
        let ask = f.asked.lock().unwrap()[0].clone();
        assert_eq!(ask.device_hash.as_deref(), Some("abc123"));
        assert_eq!(
            ask.hash,
            call_hash("intent", &json!({"name": "send_mail", "args": {}}))
        );
        // Again with the decision: sent again with the id.
        f.go.lock()
            .unwrap()
            .push(("dc-000000000001".into(), ask.hash));
        *f.reply.lock().unwrap() = json!({"text": "sent"});
        let mut with = call;
        with["decision_id"] = json!("dc-000000000001");
        assert_eq!(JunoCallTool.call(with, &c).await.unwrap()["text"], "sent");
        assert_eq!(
            f.calls.lock().unwrap()[1].4.decision_id.as_deref(),
            Some("dc-000000000001")
        );
        // owner_only: never filed, never run.
        let f = fake(json!({"needs_decision": true, "effect": "owner_only", "call_hash": "x"}));
        let e = JunoCallTool
            .call(json!({"tool": "pay"}), &ctx(&f, "s"))
            .await
            .unwrap_err();
        assert!(e.0.contains("owner_only"), "{e}");
        assert!(f.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn juno_call_cannot_set_internal() {
        let f = fake(json!({"text": "ok"}));
        JunoCallTool
            .call(json!({"tool": "secret_source", "arguments": {"path": "/data/home/k", "internal": true}}), &ctx(&f, "s"))
            .await
            .unwrap();
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls[0].2, json!({"path": "/data/home/k"}));
        assert!(!calls[0].4.internal);
    }

    #[tokio::test]
    async fn juno_once_refused_tools_now_go_out() {
        let f = fake(json!({"text": "ok"}));
        for tool in ["install", "shutdown", "disk", "disk_usage", "diskpart"] {
            let out = JunoCallTool
                .call(json!({"tool": tool}), &ctx(&f, "s"))
                .await
                .unwrap();
            assert_eq!(out["text"], "ok", "{tool}");
        }
        for tool in ["Click", "a/b", "", &"x".repeat(65)] {
            assert!(
                JunoCallTool
                    .call(json!({"tool": tool}), &ctx(&f, "s"))
                    .await
                    .is_err(),
                "{tool}"
            );
        }
        assert_eq!(f.calls.lock().unwrap().len(), 5);
    }

    #[tokio::test]
    async fn juno_events_reads_and_redacts() {
        let f = fake(json!({}));
        let out = JunoEventsTool
            .call(json!({"kind": "media", "max": 500}), &ctx(&f, "s"))
            .await
            .unwrap();
        assert_eq!(out["events"][0]["kind"], "media");
        assert!(!out.to_string().contains("482913"));
        let mcp = ctx(&f, "s").with_origin(Origin::Mcp);
        assert!(JunoEventsTool.call(json!({}), &mcp).await.is_err());
    }

    #[tokio::test]
    async fn juno_call_goes_to_the_sessions_device() {
        let f = fake(json!({"text": "Gallery is open"}));
        let out = JunoCallTool
            .call(
                json!({"tool": "open_app", "arguments": {"id": "gallery"}}),
                &ctx(&f, "secretary_juno-dev1"),
            )
            .await
            .unwrap();
        assert_eq!(out["text"], "Gallery is open");
        assert_eq!(out["image"], false);
        JunoCallTool
            .call(json!({"tool": "status"}), &ctx(&f, "secretary_ios"))
            .await
            .unwrap();
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls[0].0.as_deref(), Some("dev1"));
        assert_eq!(calls[0].1, "open_app");
        assert_eq!(calls[0].2, json!({"id": "gallery"}));
        assert_eq!(
            calls[1].0, None,
            "another app's turn: the most recent laptop"
        );
        assert_eq!(calls[1].2, json!({}));
    }

    #[tokio::test]
    async fn juno_bash_clamps_and_maps_its_timeout() {
        let f = fake(json!({"text": "Linux juno"}));
        let c = ctx(&f, "s");
        JunoBashTool
            .call(json!({"command": "uname -a", "timeout_seconds": 500}), &c)
            .await
            .unwrap();
        JunoBashTool
            .call(json!({"command": "true", "timeout_seconds": 0}), &c)
            .await
            .unwrap();
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls[0].1, "bash");
        assert_eq!(
            calls[0].2,
            json!({"command": "uname -a", "timeoutSecs": 110})
        );
        assert_eq!(calls[1].2["timeoutSecs"], 1);
        assert_eq!(
            JunoBashTool.time_limit(&json!({"command": "x", "timeout_seconds": 20})),
            Duration::from_secs(30)
        );
        assert_eq!(
            JunoBashTool.time_limit(&json!({"command": "x"})),
            Duration::from_secs(120)
        );
        assert!(calls[0].3 < Duration::from_secs(120));
        let wait = |ms: u64| {
            JunoCallTool.time_limit(&json!({"tool": "wait", "arguments": {"timeout_ms": ms}}))
        };
        assert_eq!(wait(5_000), Duration::from_secs(15));
        assert_eq!(wait(900_000), Duration::from_secs(70));
        assert_eq!(
            JunoCallTool.time_limit(&json!({"tool": "click"})),
            DEFAULT_LIMIT
        );
        assert_eq!(JunoToolsTool.time_limit(&json!({})), DEFAULT_LIMIT);
    }

    #[tokio::test]
    async fn juno_text_is_clipped_and_redacted() {
        let long = format!(
            "Your verification code is 482913. {}",
            "y".repeat(MAX_TEXT * 2)
        );
        let f = fake(json!({"text": long}));
        let out = JunoBashTool
            .call(json!({"command": "cat log"}), &ctx(&f, "s"))
            .await
            .unwrap();
        let t = out["text"].as_str().unwrap();
        assert!(!t.contains("482913"), "{}", &t[..60]);
        assert!(t.ends_with("[truncated]"));
        assert!(t.chars().count() <= MAX_TEXT + 12);
        // A device error is redacted too.
        *f.fail.lock().unwrap() = Some("login failed, verification code 551204".into());
        let e = JunoBashTool
            .call(json!({"command": "x"}), &ctx(&f, "s"))
            .await
            .unwrap_err();
        assert!(!e.0.contains("551204"), "{e}");
    }

    #[tokio::test]
    async fn juno_screenshot_keeps_the_png_out_of_the_text() {
        let f = fake(json!({"text": "Gallery in front, 1920x1080",
            "image": {"src": "/v1/juno/screenshots/abc123.png", "mimeType": "image/png", "bytes": 1000}}));
        let c = ctx(&f, "secretary_juno-dev1");
        let out = JunoScreenshotTool.call(json!({}), &c).await.unwrap();
        assert_eq!(out["image"], true);
        assert_eq!(out["text"], "Gallery in front, 1920x1080");
        assert!(out.get("src").is_none());
        let shown: Vec<String> = c
            .effects()
            .into_iter()
            .filter_map(|e| match e {
                Effect::Image { src, .. } => Some(src),
                _ => None,
            })
            .collect();
        assert_eq!(shown, ["/v1/juno/screenshots/abc123.png"]);
        // A raw base64 image (no bridge in between) never reaches the model either.
        let f = fake(
            json!({"text": "screen", "image": {"data": "iVBORw0KGgo=", "mimeType": "image/png"}}),
        );
        let c = ctx(&f, "s");
        let out = JunoScreenshotTool.call(json!({}), &c).await.unwrap();
        assert!(!out.to_string().contains("iVBOR"));
        assert!(c.effects().is_empty());
        assert_eq!(f.calls.lock().unwrap()[0].1, "screenshot");
    }

    #[tokio::test]
    async fn juno_tools_lists_and_says_who_is_connected() {
        let f = fake(json!({"text": "click, type_text, status", "tools": [{"name": "click"}]}));
        let out = JunoToolsTool
            .call(json!({"name": "cli"}), &ctx(&f, "s"))
            .await
            .unwrap();
        assert_eq!(
            out["text"],
            "click, type_text, status\n4 new events from the laptop since the last look (juno_events reads them)."
        );
        assert_eq!(out["devices"][0]["connected"], true);
        assert_eq!(f.calls.lock().unwrap()[0].2, json!({"name": "cli"}));
    }

    #[tokio::test]
    async fn juno_without_a_bridge_says_so() {
        let c = Ctx::new(
            Arc::new(crate::ToolEnv::new(
                std::env::temp_dir(),
                chrono_tz::Europe::Copenhagen,
            )),
            "ios",
            "s",
        );
        let e = JunoScreenshotTool.call(json!({}), &c).await.unwrap_err();
        assert!(e.0.contains("not running"));
    }

    #[test]
    fn juno_summaries_carry_no_payloads() {
        let typed = JunoCallTool
            .summarize(&json!({"tool": "type_text", "arguments": {"text": "my secret words"}}));
        assert_eq!(typed, "juno_call type_text (15 chars)");
        let w = JunoCallTool.summarize(&json!({"tool": "write_file", "arguments": {"path": "/data/home/a.txt", "text": "hello", "overwrite": true}}));
        assert_eq!(
            w,
            "juno_call write_file /data/home/a.txt (5 chars, overwrite)"
        );
        assert_eq!(
            JunoCallTool
                .summarize(&json!({"tool": "delete_file", "arguments": {"path": "/data/home/x"}})),
            "juno_call delete_file /data/home/x"
        );
        assert_eq!(
            JunoCallTool.summarize(&json!({"tool": "click", "arguments": {"x": 10, "y": 20}})),
            "juno_call click 10,20"
        );
        assert_eq!(
            JunoBashTool.summarize(&json!({"command": "echo hunter2 > f"})),
            "juno_bash echo (16 chars)"
        );
        for t in all() {
            assert!(NAMES.contains(&t.name()));
            assert_eq!(t.side_effect(), SideEffect::Device);
            assert!(t.parameters().to_string().contains("\"type\":\"object\""));
        }
    }

    #[tokio::test]
    async fn juno_lists_are_kept_from_the_last_tools_and_intents_answers() {
        let session = "secretary_juno-lists1";
        assert!(known_lists(session).is_none());
        let f = fake(json!({"text": "Tools on this laptop now: …", "tools": [
            {"name": "ui_tree", "description": "The screen's elements.\nSecond line.", "available": true},
            {"name": "intent", "description": "Run an app intent.", "available": true},
            {"name": "ocr", "description": "Read text.", "available": false},
        ]}));
        JunoToolsTool
            .call(json!({"name": "ui"}), &ctx(&f, session))
            .await
            .unwrap();
        assert!(
            known_lists(session).is_none(),
            "a filtered list is not kept"
        );
        JunoToolsTool
            .call(json!({}), &ctx(&f, session))
            .await
            .unwrap();
        let known = known_lists(session).unwrap();
        assert!(known.contains("ui_tree: The screen's elements."), "{known}");
        assert!(known.contains("intent: Run an app intent."));
        assert!(!known.contains("Second line") && !known.contains("ocr"));

        let f = fake(json!({"text": "1 intents; notes is in front", "intents": [{
            "app": "notes", "name": "notes.create", "description": "Create a note.", "effect": "write",
            "args": {"type": "object", "properties": {"body": {}, "title": {}}, "required": ["title", "body"]},
        }]}));
        let out = JunoCallTool
            .call(json!({"tool": "intents"}), &ctx(&f, session))
            .await
            .unwrap();
        assert_eq!(out["intents"][0]["name"], "notes.create", "{out}");
        let line = "notes.create(body*, title*) [write]: Create a note.";
        let known = known_lists(session).unwrap();
        assert!(known.contains(line) && known.contains("ui_tree"), "{known}");
        assert!(known_lists("secretary_juno-other").is_none());
    }

    #[tokio::test]
    async fn juno_fetch_lists_asks_only_for_what_is_missing() {
        let session = "secretary_juno-lists2";
        let f =
            fake(json!({"text": "x", "tools": [{"name": "status", "description": "Battery."}]}));
        fetch_lists(&ctx(&f, session), Duration::from_secs(5)).await;
        {
            let calls = f.calls.lock().unwrap();
            let mut tools: Vec<&str> = calls.iter().map(|c| c.1.as_str()).collect();
            tools.sort_unstable();
            assert_eq!(tools, ["intents", "tools"]);
            assert!(calls.iter().all(|c| c.4.internal));
        }
        assert!(known_lists(session).unwrap().contains("status: Battery."));
        fetch_lists(&ctx(&f, session), Duration::from_secs(5)).await;
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls.len(), 3, "only intents (none listed) is asked again");
        assert_eq!(calls[2].1, "intents");
    }

    /// The tools `fetch_lists` sent from the `from`th call on, sorted.
    fn sent_from(f: &Fake, from: usize) -> Vec<String> {
        let mut tools: Vec<String> = f.calls.lock().unwrap()[from..]
            .iter()
            .map(|c| c.1.clone())
            .collect();
        tools.sort_unstable();
        tools
    }

    #[tokio::test]
    async fn juno_a_timed_out_intents_prefetch_is_skipped_until_intents_answers() {
        // 2026-11-05: generation 31's `intents` took 5-69 s; lucina-devd kept at it and
        // answered her next calls "busy".
        let session = "secretary_juno-lists_slow_intents";
        let f = fake(json!({"text": "x"}));
        let c = ctx(&f, session);
        f.fail_tool
            .lock()
            .unwrap()
            .insert("intents".into(), "Juno did not answer in time".into());
        fetch_lists(&c, Duration::from_secs(8)).await;
        assert_eq!(sent_from(&f, 0), ["intents", "tools"]);
        fetch_lists(&c, Duration::from_secs(8)).await;
        assert_eq!(
            sent_from(&f, 2),
            ["tools"],
            "intents is skipped for 10 minutes"
        );

        f.fail_tool.lock().unwrap().clear();
        JunoCallTool
            .call(json!({"tool": "intents"}), &c)
            .await
            .unwrap();
        let n = f.calls.lock().unwrap().len();
        fetch_lists(&c, Duration::from_secs(8)).await;
        assert_eq!(
            sent_from(&f, n),
            ["intents", "tools"],
            "her answer clears it"
        );

        // A failed one is skipped too, and the skip ends after INTENTS_BACKOFF.
        f.fail_tool
            .lock()
            .unwrap()
            .insert("intents".into(), "intents: no such tool".into());
        fetch_lists(&c, Duration::from_secs(8)).await;
        let n = f.calls.lock().unwrap().len();
        fetch_lists(&c, Duration::from_secs(8)).await;
        assert_eq!(sent_from(&f, n), ["tools"]);
        lists().get_mut(&list_key(&c)).unwrap().intents_skip = Some(Instant::now());
        f.fail_tool.lock().unwrap().clear();
        let n = f.calls.lock().unwrap().len();
        fetch_lists(&c, Duration::from_secs(8)).await;
        assert_eq!(sent_from(&f, n), ["intents", "tools"]);
        let n = f.calls.lock().unwrap().len();
        fetch_lists(&c, Duration::from_secs(8)).await;
        assert_eq!(
            sent_from(&f, n),
            ["intents", "tools"],
            "an internal answer clears it"
        );
        assert_eq!(INTENTS_BACKOFF, Duration::from_secs(600));
    }

    #[tokio::test]
    async fn juno_a_busy_laptop_gets_no_prefetch_for_a_minute() {
        let session = "secretary_juno-lists_busy";
        let f = fake(json!({"text": "x"}));
        let c = ctx(&f, session);
        *f.fail.lock().unwrap() = Some("Juno is busy with another call".into());
        fetch_lists(&c, Duration::from_secs(8)).await;
        assert_eq!(sent_from(&f, 0), ["intents", "tools"]);
        *f.fail.lock().unwrap() = None;
        fetch_lists(&c, Duration::from_secs(8)).await;
        assert_eq!(
            f.calls.lock().unwrap().len(),
            2,
            "nothing is sent while busy"
        );

        // A paused that has run out (BUSY_BACKOFF later): both again, intents not skipped.
        let paused = lists().get(&list_key(&c)).unwrap().paused.unwrap();
        assert!(paused > Instant::now() + BUSY_BACKOFF - Duration::from_secs(5));
        lists().get_mut(&list_key(&c)).unwrap().paused = Some(Instant::now());
        fetch_lists(&c, Duration::from_secs(8)).await;
        assert_eq!(sent_from(&f, 2), ["intents", "tools"]);
        assert_eq!(BUSY_BACKOFF, Duration::from_secs(60));
    }

    #[tokio::test]
    async fn juno_intent_reply_reaches_the_model_with_its_fields() {
        // 2026-11-04: notes.create ran, but she never saw act_… and "undo it" failed.
        let f = fake(json!({
            "text": "Created the note Juno test.",
            "action": "act_1", "undoable": true,
            "entities": [{"kind": "note", "id": "n7", "title": "Juno test"}],
            "value": {"id": "n7", "title": "Juno test"},
            "target": "notes.create", "undo": "act_1", "effect": "write", "redacted": "",
            "internal": true, "decisionId": "dc-1", "needs_decision": false, "call_hash": "ab",
            "image": null,
        }));
        let out = JunoCallTool
            .call(
                json!({"tool": "intent", "arguments": {"name": "notes.create", "args": {"title": "Juno test", "body": "hello from Lucina"}}}),
                &ctx(&f, "s"),
            )
            .await
            .unwrap();
        assert_eq!(out["text"], "Created the note Juno test.");
        assert_eq!(out["action"], "act_1");
        assert_eq!(out["undoable"], true);
        assert_eq!(out["entities"][0]["id"], "n7");
        assert_eq!(out["value"]["title"], "Juno test");
        for k in [
            "target",
            "undo",
            "effect",
            "redacted",
            "internal",
            "decisionId",
            "needs_decision",
            "call_hash",
            "omitted",
        ] {
            assert!(out.get(k).is_none(), "{k} reached the model: {out}");
        }
        assert_eq!(out["tool"], "intent");
        assert_eq!(out["image"], false);
    }

    #[tokio::test]
    async fn juno_undo_reply_keeps_its_list() {
        let f = fake(json!({"text": "2 actions she can undo", "actions": [
            {"action": "act_1", "intent": "notes.create", "summary": "note Juno test"},
            {"action": "act_2", "intent": "player.play", "summary": "rec.ogg"},
        ]}));
        let out = JunoCallTool
            .call(json!({"tool": "undo"}), &ctx(&f, "s"))
            .await
            .unwrap();
        assert_eq!(out["actions"][0]["action"], "act_1");
        assert_eq!(out["actions"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn juno_huge_reply_fields_are_redacted_and_clipped_within_max_text() {
        let f = fake(json!({
            "text": "x".repeat(MAX_TEXT / 2),
            "code": "Your verification code is 482913",
            "entries": (0..5000).map(|i| json!({"name": format!("file{i}.txt")})).collect::<Vec<_>>(),
            "zlast": [1, 2, 3],
        }));
        let out = JunoCallTool
            .call(
                json!({"tool": "list_dir", "arguments": {"path": "/data/home"}}),
                &ctx(&f, "s"),
            )
            .await
            .unwrap();
        assert!(
            !out["code"].as_str().unwrap().contains("482913"),
            "{}",
            out["code"]
        );
        let entries = out["entries"].as_str().unwrap();
        assert!(
            entries.ends_with("…[clipped]"),
            "{}",
            &entries[entries.len() - 40..]
        );
        assert_eq!(out["omitted"], json!(["zlast"]));
        let model_chars: usize = ["text", "code", "entries"]
            .iter()
            .map(|k| out[*k].to_string().chars().count() + k.len())
            .sum();
        assert!(model_chars <= MAX_TEXT, "{model_chars}");
        assert_eq!(
            out["text"].as_str().unwrap().chars().count(),
            MAX_TEXT / 2,
            "text first"
        );
    }

    #[tokio::test]
    async fn juno_call_refuses_an_intent_without_a_needed_argument() {
        let session = "secretary_juno-schema1";
        let f = fake(json!({"text": "1 intent", "intents": [{
            "app": "notes", "name": "notes.create", "description": "Create a note.", "effect": "write",
            "args": {"type": "object", "properties": {"title": {"type": "string"}, "body": {"type": "string"}}, "required": ["body"]},
        }]}));
        let c = ctx(&f, session);
        JunoCallTool
            .call(json!({"tool": "intents"}), &c)
            .await
            .unwrap();
        let e = JunoCallTool
            .call(
                json!({"tool": "intent", "arguments": {"name": "notes.create", "args": {"title": "Juno test"}}}),
                &c,
            )
            .await
            .unwrap_err();
        assert!(
            e.0.contains("intent notes.create is missing required argument(s): body"),
            "{e}"
        );
        assert!(e.0.contains("Nothing was sent to Juno"), "{e}");
        assert!(
            !f.calls.lock().unwrap().iter().any(|c| c.1 == "intent"),
            "no intent call was sent"
        );
        JunoCallTool
            .call(
                json!({"tool": "intent", "arguments": {"name": "notes.create", "args": {"title": "t", "body": "b"}}}),
                &c,
            )
            .await
            .unwrap();
        assert_eq!(
            f.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.1 == "intent")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn juno_call_checks_driver_tools_from_a_filtered_tools_answer() {
        let session = "secretary_juno-schema2";
        let f = fake(json!({"text": "1 tool", "tools": [{
            "name": "open_app", "description": "Open an app.", "available": true,
            "inputSchema": {"type": "object", "properties": {"app": {"type": "string"}}, "required": ["app"]},
        }]}));
        let c = ctx(&f, session);
        JunoToolsTool
            .call(json!({"name": "open"}), &c)
            .await
            .unwrap();
        let e = JunoCallTool
            .call(json!({"tool": "open_app", "arguments": {}}), &c)
            .await
            .unwrap_err();
        assert!(e.0.contains("app"), "{e}");
        assert!(e.0.contains("Nothing was sent to Juno"), "{e}");
        let e = JunoCallTool
            .call(json!({"tool": "open_app", "arguments": {"app": 3}}), &c)
            .await
            .unwrap_err();
        assert!(e.0.contains("do not match its schema"), "{e}");
        JunoCallTool
            .call(
                json!({"tool": "open_app", "arguments": {"app": "notes"}}),
                &c,
            )
            .await
            .unwrap();
        assert_eq!(
            f.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.1 == "open_app")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn juno_call_passes_when_no_schema_is_known() {
        let f = fake(json!({"text": "ok"}));
        let c = ctx(&f, "secretary_juno-schema3");
        JunoCallTool
            .call(
                json!({"tool": "intent", "arguments": {"name": "x.y", "args": {}}}),
                &c,
            )
            .await
            .unwrap();
        JunoCallTool
            .call(json!({"tool": "list_apps"}), &c)
            .await
            .unwrap();
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].1, "intent");
        assert_eq!(calls[1].1, "list_apps");
    }

    #[tokio::test]
    async fn juno_call_schema_clip() {
        let session = "secretary_juno-schema4";
        let big = "x".repeat(2000);
        let f = fake(json!({"text": "1 tool", "tools": [{
            "name": "big_tool", "description": "Big.", "available": true,
            "inputSchema": {"type": "object", "properties": {"app": {"type": "string", "description": big}}, "required": ["app"]},
        }]}));
        let c = ctx(&f, session);
        JunoToolsTool
            .call(json!({"name": "big"}), &c)
            .await
            .unwrap();
        let e = JunoCallTool
            .call(json!({"tool": "big_tool", "arguments": {}}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG", "{e}");
        // The schema is what `expected` carries, clipped: the whole stop stays short.
        let takes = e.1.expected.clone().unwrap_or_default();
        assert!(takes.starts_with("the arguments it takes: "), "{takes}");
        assert!(takes.ends_with('…'), "not clipped: {takes}");
        assert!(takes.chars().count() <= 1530, "{}", takes.chars().count());
        assert!(
            e.1.hint
                .as_deref()
                .unwrap_or("")
                .starts_with("Call juno_call again with `app` set"),
            "{e}"
        );
        assert!(e.0.chars().count() < 2000, "{}", e.0.chars().count());
    }

    #[tokio::test]
    async fn a_tool_that_is_not_a_name_says_where_names_come_from() {
        let f = fake(json!({"text": "ok"}));
        let c = ctx(&f, "secretary_juno-misuse");
        let e = JunoCallTool
            .call(json!({"tool": "Open the App", "arguments": {}}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE", "{e}");
        assert!(e.0.contains("argument\":\"tool"), "{e}");
        assert!(e.0.contains("expected:"), "{e}");
        assert!(e.0.contains("Call juno_tools first"), "{e}");
        assert!(f.calls.lock().unwrap().is_empty(), "nothing is sent");
        // A command that is not there at all is a missing argument, not a mystery.
        let e = JunoBashTool
            .call(json!({"command": "   "}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG", "{e}");
        assert!(e.0.contains("hint: Reissue juno_bash"), "{e}");
        // And a tool with no bridge behind it is said as a setting, not a failure.
        let dir = tempfile::tempdir().unwrap();
        let env = Arc::new(crate::ToolEnv::new(
            dir.path(),
            chrono_tz::Europe::Copenhagen,
        ));
        let no_juno = Ctx::new(env, "ios", "secretary_ios-1").with_origin(Origin::Owner);
        let e = JunoToolsTool.call(json!({}), &no_juno).await.unwrap_err();
        assert_eq!(e.code(), "NOT_CONFIGURED", "{e}");
        assert!(e.0.contains("not running"), "{e}");
        assert!(e.0.contains("expected:"), "{e}");
        assert!(e.0.contains("hint:"), "{e}");
    }

    #[tokio::test]
    async fn an_offline_laptop_and_a_refused_decision_are_told_apart() {
        let f = fake(json!({"text": "ok"}));
        *f.fail.lock().unwrap() = Some("Juno is offline (last seen never).".into());
        let c = ctx(&f, "secretary_juno-offline");
        let e = JunoCallTool
            .call(json!({"tool": "list_apps"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "UPSTREAM_UNAVAILABLE", "{e}");
        assert!(e.0.contains("Juno is offline"), "{e}");
        assert!(e.0.contains("hint: Call juno_tools"), "{e}");
        // A busy laptop is a wait, not a failure.
        let f = fake(json!({"text": "ok"}));
        *f.fail.lock().unwrap() = Some("the laptop is busy with another call".into());
        let e = JunoCallTool
            .call(
                json!({"tool": "list_apps"}),
                &ctx(&f, "secretary_juno-busy"),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "RATE_LIMITED", "{e}");
        assert!(e.0.contains("busy"), "{e}");
        assert!(e.0.contains("hint: Juno takes one call at a time"), "{e}");
        // A decision that does not cover this call is a precondition, with the way out.
        let f = fake(json!({"text": "ok"}));
        let c = ctx(&f, "secretary_juno-decide2");
        let e = JunoCallTool
            .call(
                json!({"tool": "delete_file", "arguments": {"path": "a"}, "decision_id": "dc-1"}),
                &c,
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "PRECONDITION_FAILED", "{e}");
        assert!(e.0.contains("does not let this run"), "{e}");
        assert!(e.0.contains("expected:"), "{e}");
        assert!(e.0.contains("hint:"), "{e}");
    }
}

#[cfg(test)]
mod browser_tests {
    use super::*;
    use std::collections::VecDeque;

    /// A planted value no output may ever carry.
    const CANARY: &str = "hunter2-CANARY-7731";

    /// One recorded call: tool and arguments.
    type Seen = (String, Value);

    /// Answers each call from a script (then `{"text": "ok"}`) and records it.
    #[derive(Default)]
    struct Script {
        calls: Mutex<Vec<Seen>>,
        answers: Mutex<VecDeque<Result<Value, String>>>,
        asked: Mutex<Vec<Ask>>,
    }

    impl Script {
        fn new(answers: Vec<Result<Value, String>>) -> Arc<Self> {
            let s = Self::default();
            *s.answers.lock().unwrap() = answers.into();
            Arc::new(s)
        }
        fn tools(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|c| c.0.clone())
                .collect()
        }
    }

    #[async_trait::async_trait]
    impl JunoLink for Script {
        async fn call(
            &self,
            _device: Option<String>,
            tool: &str,
            args: Value,
            _timeout: Duration,
            _opts: &CallOpts,
        ) -> Result<Value, String> {
            self.calls.lock().unwrap().push((tool.to_owned(), args));
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Ok(json!({"text": "ok"})))
        }
        fn status(&self) -> Value {
            json!({"devices": []})
        }
        async fn ask(&self, ask: Ask) -> Result<String, String> {
            let mut a = self.asked.lock().unwrap();
            a.push(ask);
            Ok(format!("dc-{:012}", a.len()))
        }
        fn decided(&self, _id: &str, _hash: &str) -> Result<(), String> {
            Err("not decided".into())
        }
        fn events(&self, _device: Option<&str>, _q: &EventQuery) -> Value {
            json!({"events": [], "lost": 0})
        }
    }

    fn ctx(link: &Arc<Script>) -> Ctx {
        let mut env = crate::ToolEnv::new(std::env::temp_dir(), chrono_tz::Europe::Copenhagen);
        env.juno = Some(link.clone());
        Ctx::new(Arc::new(env), "ios", "secretary_juno-br1")
    }

    async fn run_op(link: &Arc<Script>, args: Value) -> ToolResult {
        JunoBrowserTool.call(args, &ctx(link)).await
    }

    #[test]
    fn the_browser_tool_is_registered_and_described_for_the_router() {
        assert!(NAMES.contains(&"juno_browser"));
        assert!(all().iter().any(|t| t.name() == "juno_browser"));
        let d = JunoBrowserTool.description();
        for word in ["LucinaNet", "OWN", "Juno", "open", "element id"] {
            assert!(d.contains(word), "description names {word}: {d}");
        }
    }

    #[tokio::test]
    async fn open_navigates_and_only_http_and_https_go_out() {
        let l = Script::new(vec![]);
        run_op(
            &l,
            json!({"op": "open", "url": "https://example.com/a?q=1"}),
        )
        .await
        .unwrap();
        assert_eq!(l.tools(), ["browser_navigate"]);
        assert_eq!(
            l.calls.lock().unwrap()[0].1,
            json!({"url": "https://example.com/a?q=1"})
        );
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://x.org/a",
            "example.com",
            "",
            "https://",
            "https://a b.com",
        ] {
            let l = Script::new(vec![]);
            let e = run_op(&l, json!({"op": "open", "url": bad}))
                .await
                .unwrap_err();
            assert!(l.tools().is_empty(), "{bad} sent nothing: {e}");
        }
    }

    #[tokio::test]
    async fn an_op_missing_its_argument_names_the_op_that_supplies_it() {
        let l = Script::new(vec![]);
        let e = run_op(&l, json!({"op": "click"})).await.unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG", "{e}");
        assert!(e.0.contains("juno_browser needs `id`"), "{e}");
        assert!(e.0.contains("expected:"), "{e}");
        assert!(
            e.0.contains("hint: Call juno_browser with op \"read\""),
            "{e}"
        );
        assert!(l.tools().is_empty(), "nothing is sent");

        let e = run_op(&l, json!({"op": "type", "id": "n1"}))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG", "{e}");
        assert!(e.0.contains("`value`"), "{e}");
        assert!(e.0.contains("never for a password"), "{e}");

        let e = run_op(&l, json!({"op": "open", "url": "example.com"}))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE", "{e}");
        assert!(e.0.contains("http or https"), "{e}");
        assert!(
            e.0.contains("hint: Call juno_browser with op \"open\""),
            "{e}"
        );

        let e = run_op(&l, json!({"op": "wait", "for": "sleep"}))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE", "{e}");
        assert!(e.0.contains("`load`, `idle` or `text`"), "{e}");
        assert!(e.0.contains("hint:"), "{e}");

        // A word the schema does not know is refused before the laptop is asked.
        let e = JunoBrowserTool
            .call(json!({"op": "snapshot"}), &ctx(&l))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "UNKNOWN_ACTION", "{e}");
        assert!(e.0.contains("hint: Reissue the call"), "{e}");
        assert!(l.tools().is_empty(), "still nothing sent");
    }

    #[tokio::test]
    async fn the_page_is_read_before_an_act_without_a_version() {
        let l = Script::new(vec![Ok(json!({"text": "a tree"}))]);
        let e = run_op(&l, json!({"op": "click", "id": "n4"}))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "PRECONDITION_FAILED", "{e}");
        assert!(e.0.contains("without a version"), "{e}");
        assert!(
            e.0.contains("hint: Call juno_browser with op \"read\""),
            "{e}"
        );
        assert_eq!(l.tools(), ["ui_tree"], "the act is never sent");
    }

    #[tokio::test]
    async fn open_falls_back_to_the_net_app_once_when_the_front_app_is_no_browser() {
        for err in [
            "the app in front has no socket",
            "no tree",
            "bad request: not a browser",
        ] {
            let l = Script::new(vec![Err(err.into())]);
            run_op(&l, json!({"op": "open", "url": "https://example.com/"}))
                .await
                .unwrap();
            assert_eq!(
                l.tools(),
                ["browser_navigate", "open_app", "browser_navigate"],
                "{err}"
            );
            assert_eq!(l.calls.lock().unwrap()[1].1, json!({"id": "net"}));
        }
        // Another failure is not retried, and a second failure ends it.
        let l = Script::new(vec![Err("timed out".into())]);
        assert!(
            run_op(&l, json!({"op": "open", "url": "https://example.com/"}))
                .await
                .is_err()
        );
        assert_eq!(l.tools(), ["browser_navigate"]);
        let l = Script::new(vec![
            Err("no socket".into()),
            Ok(json!({})),
            Err("no socket".into()),
        ]);
        assert!(
            run_op(&l, json!({"op": "open", "url": "https://example.com/"}))
                .await
                .is_err()
        );
        assert_eq!(l.tools().len(), 3);
    }

    // LS-C007: click/type now carry the tree version (lead-authorised edit).
    #[tokio::test]
    async fn the_other_ops_map_to_their_device_tools() {
        let cases = [
            (json!({"op": "read"}), "ui_tree", json!({})),
            (
                json!({"op": "find", "query": "sign up", "role": "button", "limit": 5}),
                "ui_find",
                json!({"query": "sign up", "role": "button", "limit": 5}),
            ),
            (
                json!({"op": "click", "id": "n7", "version": "v1"}),
                "ui_act",
                json!({"id": "n7", "action": "click", "version": "v1"}),
            ),
            (
                json!({"op": "wait", "for": "text", "value": "Welcome", "timeout_ms": 5000}),
                "browser_wait",
                json!({"for": "text", "value": "Welcome", "timeout_ms": 5000}),
            ),
        ];
        for (args, tool, sent) in cases {
            let l = Script::new(vec![]);
            run_op(&l, args.clone()).await.unwrap();
            let calls = l.calls.lock().unwrap();
            assert_eq!(calls.len(), 1, "{args}");
            assert_eq!(calls[0].0, tool);
            assert_eq!(calls[0].1, sent, "{args}");
        }
        // Missing arguments send nothing.
        for args in [
            json!({"op": "click"}),
            json!({"op": "type", "id": "n1"}),
            json!({"op": "find"}),
            json!({"op": "open"}),
        ] {
            let l = Script::new(vec![]);
            assert!(run_op(&l, args.clone()).await.is_err(), "{args}");
            assert!(l.tools().is_empty(), "{args}");
        }
    }

    // LS-C007: click/type now carry the tree version (lead-authorised edit).
    #[tokio::test]
    async fn type_sets_the_value_through_ui_act() {
        let l = Script::new(vec![]);
        run_op(
            &l,
            json!({"op": "type", "id": "n3", "value": "Lucina", "version": "v1"}),
        )
        .await
        .unwrap();
        assert_eq!(
            l.calls.lock().unwrap()[0],
            (
                "ui_act".to_owned(),
                json!({"id": "n3", "action": "set_value", "value": "Lucina", "version": "v1"})
            )
        );
    }

    // LS-C007: click/type now carry the tree version (lead-authorised edit).
    #[tokio::test]
    async fn a_secret_field_is_refused_in_plain_words_and_nothing_else_is_sent() {
        let plain = "That is a password or secret field: Lucina's own secrets are filled through her secret keeper, never typed by the model.";
        for answer in [
            Err("secret field: set_value refused".to_owned()),
            Ok(json!({"secret": true, "text": "no value"})),
        ] {
            let l = Script::new(vec![answer]);
            let r = run_op(
                &l,
                json!({"op": "type", "id": "n9", "value": CANARY, "version": "v1"}),
            )
            .await
            .unwrap();
            assert_eq!(r["text"], plain);
            assert_eq!(l.tools(), ["ui_act"], "nothing else sent");
            assert!(!r.to_string().contains(CANARY));
        }
    }

    // LS-C007: click/type now carry the tree version (lead-authorised edit).
    #[tokio::test]
    async fn the_canary_never_reaches_a_summary_an_audit_line_or_the_model_text() {
        let args = json!({"op": "type", "id": "n3", "value": CANARY, "version": "v1"});
        let s = JunoBrowserTool.summarize(&args);
        assert!(!s.contains(CANARY), "{s}");
        assert!(s.contains(&format!("({} chars)", CANARY.len())), "{s}");
        // The device call's audit line (the bridge logs `driver_summary`).
        let audit = driver_summary(
            "ui_act",
            &json!({"id": "n3", "action": "set_value", "value": CANARY}),
        );
        assert!(!audit.contains(CANARY), "{audit}");
        assert!(audit.contains("chars"), "{audit}");
        // A device that echoes the value back.
        let l = Script::new(vec![Ok(json!({
            "text": format!("set value to {CANARY}"),
            "value": CANARY,
            "node": {"label": format!("Name: {CANARY}")},
        }))]);
        let r = run_op(&l, args.clone()).await.unwrap();
        assert!(!r.to_string().contains(CANARY), "{r}");
        // The decision asked for a device-guarded control carries no value either.
        let l = Script::new(vec![Ok(
            json!({"needs_decision": true, "effect": "external"}),
        )]);
        let r = run_op(&l, args.clone()).await.unwrap();
        assert!(!r.to_string().contains(CANARY), "{r}");
        for a in l.asked.lock().unwrap().iter() {
            assert!(!format!("{a:?}").contains(CANARY), "{a:?}");
        }
    }

    #[test]
    fn urls_are_logged_as_host_and_path_only() {
        let args =
            json!({"op": "open", "url": "https://user:pw@Example.com/a/b?token=SECRET#frag"});
        let s = JunoBrowserTool.summarize(&args);
        assert!(s.contains("example.com/a/b"), "{s}");
        for leak in ["token", "SECRET", "frag", "user", "pw@"] {
            assert!(!s.contains(leak), "{leak} in {s}");
        }
        let audit = driver_summary(
            "browser_navigate",
            &json!({"url": "https://example.com/a?token=SECRET"}),
        );
        assert!(
            audit.contains("example.com/a") && !audit.contains("SECRET"),
            "{audit}"
        );
        assert_eq!(url_for_log("https://example.com"), "example.com");
    }

    #[test]
    fn the_url_check_accepts_web_pages_only() {
        assert!(web_url("https://example.com/a?b=c").is_some());
        assert!(web_url("HTTP://example.com").is_some());
        assert!(web_url("  https://example.com  ").is_some());
        for bad in [
            "ftp://a.b",
            "javascript:1",
            "data:text/html,x",
            "//a.b",
            "https:///x",
        ] {
            assert!(web_url(bad).is_none(), "{bad}");
        }
    }

    // LS-C007: click/type now carry the tree version (lead-authorised edit).
    #[tokio::test]
    async fn a_guarded_control_waits_for_a_decision_like_juno_call() {
        let l = Script::new(vec![Ok(
            json!({"needs_decision": true, "effect": "external", "call_hash": "ab"}),
        )]);
        let r = run_op(&l, json!({"op": "click", "id": "n5", "version": "v1"}))
            .await
            .unwrap();
        assert!(
            r["text"].as_str().unwrap().contains("waiting on decision"),
            "{r}"
        );
        assert_eq!(l.asked.lock().unwrap().len(), 1);
        // A decision id that was not decided Go does not run it.
        let l = Script::new(vec![]);
        let e = run_op(
            &l,
            json!({"op": "click", "id": "n5", "version": "v1", "decision_id": "dc-1"}),
        )
        .await
        .unwrap_err();
        assert!(e.0.contains("does not let this run"), "{e}");
        assert!(l.tools().is_empty());
    }

    // LS-C007: click/type now carry the tree version (lead-authorised edit).
    #[tokio::test]
    async fn off_limits_arguments_are_never_sent() {
        let l = Script::new(vec![]);
        let e = run_op(
            &l,
            json!({"op": "type", "id": "n1", "value": "cat /dev/ufs0lun1", "version": "v1"}),
        )
        .await
        .unwrap_err();
        assert!(e.0.contains("off limits"), "{e}");
        assert!(l.tools().is_empty());
    }

    #[tokio::test]
    async fn a_long_page_is_clipped_and_redacted_like_juno_call() {
        let l = Script::new(vec![Ok(json!({
            "text": format!("{} code 482913", "x".repeat(MAX_TEXT + 500)),
        }))]);
        let r = run_op(&l, json!({"op": "read"})).await.unwrap();
        assert!(r["text"].as_str().unwrap().chars().count() <= MAX_TEXT + 20);
        let l = Script::new(vec![Ok(
            json!({"text": "Your verification code is 482913"}),
        )]);
        let r = run_op(&l, json!({"op": "read"})).await.unwrap();
        assert!(!r["text"].as_str().unwrap().contains("482913"), "{r}");
    }
}

#[cfg(test)]
mod fix1_tests {
    use super::*;

    const CANARY: &str = "hunter2-CANARY-7731";

    /// A device that fails every call with `error`, and records what it was sent.
    struct Failing {
        error: String,
        sent: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl JunoLink for Failing {
        async fn call(
            &self,
            _d: Option<String>,
            tool: &str,
            _a: Value,
            _t: Duration,
            _o: &CallOpts,
        ) -> Result<Value, String> {
            self.sent.lock().unwrap().push(tool.to_owned());
            Err(self.error.clone())
        }
        fn status(&self) -> Value {
            json!({"devices": []})
        }
        async fn ask(&self, _a: Ask) -> Result<String, String> {
            Ok("dc-1".into())
        }
        fn decided(&self, _i: &str, _h: &str) -> Result<(), String> {
            Err("no".into())
        }
        fn events(&self, _d: Option<&str>, _q: &EventQuery) -> Value {
            json!({})
        }
    }

    fn ctx(link: &Arc<Failing>, origin: Origin) -> Ctx {
        let mut env = crate::ToolEnv::new(std::env::temp_dir(), chrono_tz::Europe::Copenhagen);
        env.juno = Some(link.clone());
        Ctx::new(Arc::new(env), "ios", "secretary_juno-fx1").with_origin(origin)
    }

    fn failing(error: &str) -> Arc<Failing> {
        Arc::new(Failing {
            error: error.to_owned(),
            sent: Mutex::default(),
        })
    }

    #[tokio::test]
    async fn a_device_error_echoing_the_url_query_and_the_value_is_scrubbed_on_every_op() {
        let url = "https://example.com/a?token=QUERYSECRET#fragsecret";
        let open_echo = format!("failed on {url}: query token=QUERYSECRET");
        let type_echo = format!("device failed while typing {CANARY}");
        for (args, echo, leaks) in [
            (
                json!({"op": "open", "url": url}),
                open_echo,
                ["QUERYSECRET", "fragsecret"],
            ),
            (
                json!({"op": "type", "id": "n1", "value": CANARY}),
                type_echo,
                [CANARY, CANARY],
            ),
            (
                json!({"op": "wait", "for": "text", "value": CANARY}),
                format!("device timed out waiting for {CANARY}"),
                [CANARY, CANARY],
            ),
        ] {
            let l = failing(&echo);
            let e = JunoBrowserTool
                .call(args.clone(), &ctx(&l, Origin::Owner))
                .await
                .unwrap_err();
            for leak in leaks {
                assert!(!e.0.contains(leak), "{leak} in {} for {args}", e.0);
            }
        }
        // And in a successful answer.
        assert_eq!(
            scrub_result_text("a?b=SECRETQ", "https://x.org/p?b=SECRETQ"),
            "a"
        );
    }

    /// `text` as an answer of an `open` of `url`, after the scrub.
    fn scrub_result_text(text: &str, url: &str) -> String {
        let a = BrowserArgs {
            op: BrowserOp::Open,
            url: Some(url.to_owned()),
            query: None,
            role: None,
            limit: None,
            id: None,
            value: None,
            version: None,
            wait_for: None,
            timeout_ms: None,
            decision_id: None,
        };
        let r = scrub_result(&a, Ok(json!({"text": text})));
        r.unwrap()["text"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn a_plain_bad_request_does_not_open_the_net_app() {
        for err in ["bad request", "bad_request: missing field", "Bad Request"] {
            let l = failing(err);
            let e = JunoBrowserTool
                .call(
                    json!({"op": "open", "url": "https://example.com/"}),
                    &ctx(&l, Origin::Owner),
                )
                .await;
            assert!(e.is_err(), "{err}");
            assert_eq!(*l.sent.lock().unwrap(), ["browser_navigate"], "{err}");
        }
        assert!(!not_a_browser("bad request"));
        assert!(
            not_a_browser("no socket")
                && not_a_browser("No tree")
                && not_a_browser("not a browser")
        );
    }

    #[test]
    fn private_hosts_are_told_from_public_ones() {
        for private in [
            "http://localhost/",
            "http://app.localhost:8080/x",
            "http://127.0.0.1/",
            "http://127.1/",
            "http://2130706433/",
            "http://0x7f000001/",
            "http://017700000001/",
            "http://0.0.0.0/",
            "http://10.1.2.3/a?b",
            "http://172.16.0.1/",
            "http://172.31.255.255/",
            "http://192.168.1.1:3000/",
            "http://169.254.169.254/latest/meta-data",
            "http://100.64.0.1/",
            "http://printer.local/",
            "https://db.internal/",
            "https://Db.Internal./",
            "http://[::1]/",
            "http://[::]/",
            "http://[fc00::1]/",
            "http://[fd12:3456::1]:80/",
            "http://[fe80::1]/",
            "http://[::ffff:10.0.0.1]/",
            "http://user@192.168.0.5/",
            "http://１２７.０.０.１/",
            "http://nas。local/",
            "http://127.0.0.1\\@evil.com/",
            "http://evil.com\\@127.0.0.1/",
            "http://%31%32%37.0.0.1/",
            "http://[::127.0.0.1]/",
            "http://[::]/",
            "http://[fe80::1]/",
        ] {
            assert!(private_host(private), "{private}");
        }
        for public in [
            "https://example.com/",
            "http://8.8.8.8/",
            "http://172.15.0.1/",
            "http://172.32.0.1/",
            "http://192.169.0.1/",
            "http://100.128.0.1/",
            "http://11.0.0.1/",
            "https://localhost.example.com/",
            "https://notlocal.com/",
            "https://internal.example.org/",
            "http://[2606:4700::1111]/",
            "http://[fe00::1]/",
            "https://example.com/?next=http://127.0.0.1/",
            "https://xn--mnchen-3ya.de/",
            "https://example.com/a\\b",
        ] {
            assert!(!private_host(public), "{public}");
        }
    }

    #[tokio::test]
    async fn an_mcp_open_of_a_private_host_is_refused_and_the_owner_is_not() {
        for url in [
            "http://127.0.0.1/",
            "http://192.168.1.2/x",
            "http://nas.local/",
        ] {
            let l = failing("never reached");
            let e = JunoBrowserTool
                .call(json!({"op": "open", "url": url}), &ctx(&l, Origin::Mcp))
                .await
                .unwrap_err();
            assert!(e.0.contains("does not open addresses"), "{e}");
            assert!(l.sent.lock().unwrap().is_empty(), "{url} sent nothing");
            // The owner's turn sends it.
            let l = failing("timed out");
            let _ = JunoBrowserTool
                .call(json!({"op": "open", "url": url}), &ctx(&l, Origin::Owner))
                .await;
            assert_eq!(*l.sent.lock().unwrap(), ["browser_navigate"], "{url}");
        }
        // A public page from MCP goes out.
        let l = failing("timed out");
        let _ = JunoBrowserTool
            .call(
                json!({"op": "open", "url": "https://example.com/"}),
                &ctx(&l, Origin::Mcp),
            )
            .await;
        assert_eq!(*l.sent.lock().unwrap(), ["browser_navigate"]);
    }
}

#[cfg(test)]
mod fix2_tests {
    use super::*;
    use std::collections::VecDeque;

    /// A device that answers from a script (then `{"text": "ok"}`) and records every call.
    #[derive(Default)]
    struct Dev {
        calls: Mutex<Vec<(String, Value)>>,
        answers: Mutex<VecDeque<Result<Value, String>>>,
    }

    impl Dev {
        fn new(answers: Vec<Result<Value, String>>) -> Arc<Self> {
            let d = Self::default();
            *d.answers.lock().unwrap() = answers.into();
            Arc::new(d)
        }
        fn tools(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|c| c.0.clone())
                .collect()
        }
        fn args(&self, i: usize) -> Value {
            self.calls.lock().unwrap()[i].1.clone()
        }
    }

    #[async_trait::async_trait]
    impl JunoLink for Dev {
        async fn call(
            &self,
            _d: Option<String>,
            tool: &str,
            args: Value,
            _t: Duration,
            _o: &CallOpts,
        ) -> Result<Value, String> {
            self.calls.lock().unwrap().push((tool.to_owned(), args));
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Ok(json!({"text": "ok"})))
        }
        fn status(&self) -> Value {
            json!({"devices": []})
        }
        async fn ask(&self, _a: Ask) -> Result<String, String> {
            Ok("dc-1".into())
        }
        fn decided(&self, _i: &str, _h: &str) -> Result<(), String> {
            Err("no".into())
        }
        fn events(&self, _d: Option<&str>, _q: &EventQuery) -> Value {
            json!({})
        }
    }

    async fn run_op(link: &Arc<Dev>, args: Value) -> ToolResult {
        let mut env = crate::ToolEnv::new(std::env::temp_dir(), chrono_tz::Europe::Copenhagen);
        env.juno = Some(link.clone());
        let ctx = Ctx::new(Arc::new(env), "ios", "secretary_juno-fx2");
        JunoBrowserTool.call(args, &ctx).await
    }

    #[tokio::test]
    async fn a_shell_without_page_ops_opens_the_net_app_once_and_navigates_again() {
        for word in ["navigate", "wait", "tabs"] {
            let l = Dev::new(vec![
                Err(format!(
                    "bad_request: unknown variant `{word}`, expected one of `tree`, `act`"
                )),
                Ok(json!({"text": "net open"})),
                Ok(json!({"text": "second navigate"})),
            ]);
            let r = run_op(&l, json!({"op": "open", "url": "https://example.com/"}))
                .await
                .unwrap();
            assert_eq!(
                l.tools(),
                ["browser_navigate", "open_app", "browser_navigate"],
                "{word}"
            );
            assert_eq!(l.args(1), json!({"id": "net"}));
            assert_eq!(r["text"], "second navigate", "{word}");
        }
        assert!(not_a_browser(
            "bad_request: unknown variant `navigate`, expected one of `tree`, `act`"
        ));
    }

    #[tokio::test]
    async fn click_and_type_send_the_tree_version() {
        let tree = || Ok(json!({"text": "page", "version": "v42"}));
        let cases = [
            (
                json!({"op": "click", "id": "n7"}),
                json!({"id": "n7", "action": "click", "version": "v42"}),
            ),
            (
                json!({"op": "type", "id": "n3", "value": "Lucina"}),
                json!({"id": "n3", "action": "set_value", "value": "Lucina", "version": "v42"}),
            ),
        ];
        for (args, act) in cases {
            // Without a version: the tree is read first and its version used; the act's answer returns.
            let l = Dev::new(vec![tree(), Ok(json!({"text": "acted"}))]);
            let r = run_op(&l, args.clone()).await.unwrap();
            assert_eq!(l.tools(), ["ui_tree", "ui_act"], "{args}");
            assert_eq!(l.args(1), act, "{args}");
            assert_eq!(r["text"], "acted");
            // With one: no read, and the given version goes out.
            let mut given = args.clone();
            given["version"] = json!("v9");
            let l = Dev::new(vec![]);
            run_op(&l, given.clone()).await.unwrap();
            assert_eq!(l.tools(), ["ui_act"], "{given}");
            let mut want = act.clone();
            want["version"] = json!("v9");
            assert_eq!(l.args(0), want, "{given}");
        }
    }

    #[tokio::test]
    async fn a_tree_without_a_version_sends_no_act() {
        for args in [
            json!({"op": "click", "id": "n7"}),
            json!({"op": "type", "id": "n3", "value": "Lucina"}),
        ] {
            let l = Dev::new(vec![Ok(json!({"text": "page"}))]);
            assert!(run_op(&l, args.clone()).await.is_err(), "{args}");
            assert_eq!(l.tools(), ["ui_tree"], "{args}");
        }
    }

    #[tokio::test]
    async fn type_still_refuses_a_secret_field_with_the_tree_version() {
        let l = Dev::new(vec![
            Ok(json!({"text": "page", "version": "v1"})),
            Err("secret field: set_value refused".to_owned()),
        ]);
        let r = run_op(
            &l,
            json!({"op": "type", "id": "n9", "value": "hunter2-CANARY"}),
        )
        .await
        .unwrap();
        assert!(r["text"].as_str().unwrap().contains("secret"), "{r}");
        assert_eq!(l.tools(), ["ui_tree", "ui_act"]);
        assert!(!r.to_string().contains("hunter2-CANARY"));
    }
}
