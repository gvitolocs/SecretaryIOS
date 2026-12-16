//! LucinaPhone: fast, native tools for Lucina's own Android phone (LS-C022).
//!
//! `android_bash` / `android_call` drive the phone the way they drive a Linux
//! desktop: one opaque Waydroid surface, a full PNG screenshot and
//! `adb shell input tap` guessed at pixel coordinates — 10-25 s a step, and no
//! Android widget in sight. These four tools do the same work natively over the
//! very same authenticated transport (`/v1/computer/call`, sandbox `android`,
//! op `bash`), but they read the phone's own accessibility tree
//! (`uiautomator dump`) and act on elements by text, id or description:
//!
//! - `android_ui_tree`: the visible interactive nodes as a numbered list, plus
//!   the foreground package/activity.
//! - `android_act`: 1-20 deterministic actions — tap by text/id/description, tap
//!   x y, type, key, swipe, wait for text, launch, stop, list apps — in as few
//!   round-trips as possible, and the tree that comes back.
//! - `android_notifications`: `dumpsys notification --noredact` as a list.
//! - `android_mfa`: Microsoft Authenticator number matching, and TOTP reading.
//!
//! Strict target safety: every command names one adb serial —
//! `LUCINA_ANDROID_ADB_SERIAL`, defaulting to [`DEFAULT_SERIAL`], Lucina's
//! Waydroid phone on tetris — and the call is refused before anything is sent
//! when that serial is not a connected Waydroid phone ([`TargetError`]). Only a
//! caller that names no serial at all gets [`resolve`]'s discovery, which takes
//! the single connected phone that reads as Lucina's and refuses when there are
//! several. Nothing here falls back to "whatever device adb has", so the owner's
//! other phones are never addressed.
//!
//! Nothing is persisted and nothing is logged but the tool name and the caller:
//! an MFA code is typed into the phone and never echoed back or stored.

use std::time::{Duration, Instant};

use reqwest::Method;
use rmcp::model::{ContentBlock, JsonObject};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use crate::computer::{bad, clip, parse};
use crate::tools::{ToolError, Tools};

/// The adb program of Lucina's Android sandbox (`/usr/bin/adb` on tetris, on `PATH`).
pub const ADB: &str = "adb";
/// `LUCINA_ANDROID_ADB_SERIAL`: the one phone these tools address.
pub const SERIAL_ENV: &str = "LUCINA_ANDROID_ADB_SERIAL";
/// Lucina's phone: Waydroid on tetris, a Nothing CMF Phone 1.
pub const DEFAULT_SERIAL: &str = "192.168.240.112:5555";
/// The sandbox every command of these tools runs in.
const SANDBOX: &str = "android";
/// The dump file on the phone.
const DUMP: &str = "/sdcard/lucina-phone.xml";
/// Longest a UI tree is kept.
const MAX_NODES: usize = 400;
/// Longest a rendered tree shows.
const MAX_LINES: usize = 80;
/// Longest a notification list or a code list shows.
const MAX_NOTES: usize = 30;
/// Longest one field of a node, a notification or a code.
const MAX_FIELD: usize = 160;
/// `wait_text` never waits longer than this.
pub const MAX_WAIT_MS: u64 = 15_000;
/// `android_act` runs at most this many actions per call.
const MAX_ACTIONS: usize = 20;
/// Longest one swipe takes.
const MAX_SWIPE_MS: u64 = 5_000;
/// Longest a coordinate is, pixels on the phone's screen.
const MAX_COORD: u32 = 4096;
/// The section markers of one guarded round-trip: echoed by the device script so
/// the sections can be told apart in the output that comes back.
const M_PROPS: &str = "@@LUCINA_PROPS@@";
const M_DUMP: &str = "@@LUCINA_DUMP@@";
const M_FOCUS: &str = "@@LUCINA_FOCUS@@";
/// Echoed by the dump script in place of the tree when `uiautomator dump` did not
/// write one, so a failed dump is an error and never the XML of an older screen.
const M_DUMP_FAIL: &str = "@@LUCINA_DUMP_FAILED@@";
/// What the device script waits between two actions of one batch, so the phone
/// has settled before the next one is tapped into it.
const SETTLE: &str = "sleep 0.25";
/// The properties that say whether a device is Lucina's phone.
const PROPS_SCRIPT: &str = "getprop ro.product.model; getprop ro.product.manufacturer";
/// Microsoft and Google Authenticator, the two apps `android_mfa` knows.
const MS_AUTHENTICATOR: &str = "com.azure.authenticator";
const GOOGLE_AUTHENTICATOR: &str = "com.google.android.apps.authenticator2";
/// Key names `android_act` accepts, and their keycodes.
const KEYWORDS: [(&str, u32); 8] = [
    ("BACK", 4),
    ("HOME", 3),
    ("ENTER", 66),
    ("TAB", 61),
    ("DEL", 67),
    ("APP_SWITCH", 187),
    ("MOVE_END", 123),
    ("MOVE_HOME", 122),
];

/// A reason as a refusal the model can act on.
fn refuse(why: String) -> ToolError {
    bad(why)
}

// -------------------------------------------------------------------- target

/// An adb serial: `host:port`, `emulator-5554`, a device id. No shell or option
/// metacharacters, never a leading dash, at most 128 bytes.
pub fn safe_serial(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// An Android package name: `com.azure.authenticator`.
pub fn package_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_'))
}

/// A component `am start -n` takes: `package/.Activity` or `package/pkg.Activity`.
pub fn component_ok(s: &str) -> bool {
    match s.split_once('/') {
        Some((pkg, act)) => {
            package_ok(pkg)
                && !act.is_empty()
                && act.len() <= 200
                && act
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'$'))
        }
        None => false,
    }
}

/// Models that are Lucina's phone: Waydroid on tetris and the AOSP images it runs.
const PHONE_MODELS: &[&str] = &[
    "waydroid",
    "nothing",
    "cmf",
    "sdk_gphone",
    "google_sdk",
    "aosp",
    "generic",
];
/// Models that are somebody else's phone: never addressed, an `s20` among them.
const OTHER_PHONES: &[&str] = &[
    "samsung", "sm-", "galaxy", "oneplus", "huawei", "honor", "xiaomi", "redmi", "realme", "oppo",
    "vivo", "motorola", "nokia", "iphone",
];

/// Whether a model is Lucina's phone.
pub fn is_lucina_phone(model: &str) -> bool {
    let m = model.to_lowercase();
    PHONE_MODELS.iter().any(|p| m.contains(p))
}

/// Whether a model is some other person's phone.
pub fn is_other_phone(model: &str) -> bool {
    let m = model.to_lowercase();
    OTHER_PHONES.iter().any(|p| m.contains(p))
}

/// One line of `adb devices -l`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub serial: String,
    /// `device`, `offline`, `unauthorized`, …
    pub state: String,
    /// The `model:` of the `-l` extras; empty when adb did not report one.
    pub model: String,
}

/// The devices of an `adb devices -l` output.
pub fn parse_devices(out: &str) -> Vec<Device> {
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('*') && !l.starts_with("List of"))
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let serial = words.next()?.to_owned();
            let state = words.next()?.to_owned();
            let model = l
                .split_whitespace()
                .find_map(|w| w.strip_prefix("model:"))
                .unwrap_or("")
                .to_owned();
            Some(Device {
                serial,
                state,
                model,
            })
        })
        .collect()
}

/// Why there is no phone to drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetError {
    /// The configured serial is not an adb serial.
    BadSerial(String),
    /// Nothing is connected to adb at all.
    NoDevices,
    /// The configured serial is not among the connected devices.
    NotConnected(String),
    /// Connected, but offline or not authorized.
    NotReady,
    /// Connected, but not Lucina's phone.
    NotPhone(String),
    /// Several phones and no configured serial to choose between them.
    Ambiguous(Vec<String>),
}

impl TargetError {
    /// A refusal in words the model can act on.
    pub fn why(&self) -> String {
        match self {
            TargetError::BadSerial(s) => format!(
                "`{SERIAL_ENV}` is not an adb serial ({s}); it must be letters, digits, . _ : - and at most 128 characters."
            ),
            TargetError::NoDevices => {
                "No Android device is connected to adb on Lucina's phone sandbox, so nothing was done. Check Waydroid on tetris (`waydroid status`)."
                    .to_owned()
            }
            TargetError::NotConnected(s) => format!(
                "Lucina's phone ({s}) is not connected to adb right now, so nothing was done; check {SERIAL_ENV} and Waydroid on tetris. Nothing else was touched."
            ),
            TargetError::NotReady => {
                "Lucina's phone is connected but offline or not authorized in adb, so nothing was done."
                    .to_owned()
            }
            TargetError::NotPhone(m) if m.as_str() == "unknown" => format!(
                "Neither `adb devices -l` nor the device's own properties reported a model, so the connected device cannot be verified as Lucina's phone and nothing was done. Check Waydroid on tetris (`waydroid status`) and {SERIAL_ENV}."
            ),
            TargetError::NotPhone(m) => format!(
                "The device adb answered is not Lucina's Waydroid phone (model {m:?}), so nothing was done: these tools never touch another phone."
            ),
            TargetError::Ambiguous(serials) => format!(
                "Several Android phones are connected ({}) and {SERIAL_ENV} does not name one, so nothing was done.",
                serials.join(", ")
            ),
        }
    }
}

/// The device script that reads the phone's properties, after the device list.
pub fn guard_command(configured: Option<&str>) -> String {
    match configured.filter(|s| safe_serial(s)) {
        Some(s) => format!(
            "{ADB} devices -l; echo {M_PROPS}; {}",
            adb_call(s, PROPS_SCRIPT)
        ),
        None => format!("{ADB} devices -l"),
    }
}

/// The text after a marker, up to the next marker or the end of the output.
fn after<'a>(out: &'a str, marker: &str) -> &'a str {
    let Some(i) = out.find(marker) else {
        return "";
    };
    let rest = &out[i + marker.len()..];
    let stop = [M_PROPS, M_DUMP, M_DUMP_FAIL, M_FOCUS]
        .iter()
        .filter_map(|m| rest.find(*m))
        .min()
        .unwrap_or(rest.len());
    rest[..stop].trim()
}

/// The phone to drive, or why there is none. `out` is a [`guard_command`] output.
pub fn resolve(configured: Option<&str>, out: &str) -> Result<String, TargetError> {
    let configured = configured.map(str::trim).filter(|s| !s.is_empty());
    if let Some(s) = configured {
        if !safe_serial(s) {
            return Err(TargetError::BadSerial(s.to_owned()));
        }
    }
    let devices_out = match out.find(M_PROPS) {
        Some(i) => out[..i].trim(),
        None => out.trim(),
    };
    let all = parse_devices(devices_out);
    let props = after(out, M_PROPS);
    let model = props.lines().next().unwrap_or("").trim();
    match configured {
        Some(want) => {
            // The configured serial decides, and only its own state matters: a
            // phone that is not authorized is not a reason to reach for another.
            let d = match all.iter().find(|d| d.serial == want) {
                None => return Err(TargetError::NotConnected(want.to_owned())),
                Some(d) if d.state != "device" => return Err(TargetError::NotReady),
                Some(d) => d,
            };
            // `adb devices -l` does not always report a model over TCP; the
            // properties decide then. When neither of them answers, the device is
            // not verified, and an unverified device is never driven.
            let known = if model.is_empty() {
                d.model.as_str()
            } else {
                model
            };
            if known.is_empty() {
                return Err(TargetError::NotPhone("unknown".to_owned()));
            }
            if is_other_phone(known) || !is_lucina_phone(known) {
                return Err(TargetError::NotPhone(known.to_owned()));
            }
            Ok(want.to_owned())
        }
        None => {
            let phones: Vec<String> = all
                .iter()
                .filter(|d| d.state == "device" && safe_serial(&d.serial))
                .filter(|d| is_lucina_phone(&d.model))
                .map(|d| d.serial.clone())
                .collect();
            if phones.is_empty() {
                return Err(TargetError::NoDevices);
            }
            match phones.len() {
                1 => Ok(phones[0].clone()),
                _ => Err(TargetError::Ambiguous(phones)),
            }
        }
    }
}

// ----------------------------------------------------------------- ui tree

/// One node of the `uiautomator` tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// The short class name, `Button` rather than `android.widget.Button`.
    pub class: String,
    pub text: String,
    pub desc: String,
    /// The full resource id, `com.azure.authenticator:id/yes`.
    pub resource_id: String,
    /// The centre of the node's bounds, the point a tap goes to.
    pub x: i32,
    pub y: i32,
    pub bounds: String,
    pub clickable: bool,
    pub editable: bool,
    pub focused: bool,
    pub checked: bool,
    pub password: bool,
    pub enabled: bool,
}

/// An XML attribute of one tag: `text="Yes"`. Zero dependencies, and the dumps
/// are machine-generated, so no escaping surprises but the five entities.
fn attr<'a>(tag: &'a str, name: &str) -> &'a str {
    let pat = format!(" {name}=\"");
    tag.find(&pat)
        .map(|i| &tag[i + pat.len()..])
        .and_then(|r| r.find('"').map(|j| &r[..j]))
        .unwrap_or("")
}

fn unescape_xml(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#10;", " ")
        .replace("&amp;", "&")
}

/// The centre of a `bounds="[x1,y1][x2,y2]"`, when it has an area at all.
fn centre(bounds: &str) -> Option<(i32, i32)> {
    let n: Vec<i32> = bounds
        .split(|c: char| !c.is_ascii_digit() && c != '-')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    (n.len() == 4 && n[2] > n[0] && n[3] > n[1]).then(|| ((n[0] + n[2]) / 2, (n[1] + n[3]) / 2))
}

/// The nodes of a `uiautomator dump`, in document order, without the ones that
/// have no area (an invisible node) and past `MAX_NODES`.
pub fn parse_nodes(xml: &str) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find('<') {
        rest = &rest[i..];
        let Some(end) = rest.find('>') else { break };
        let tag = &rest[..=end];
        rest = &rest[end + 1..];
        if !tag.starts_with("<node") || out.len() >= MAX_NODES {
            continue;
        }
        let Some((x, y)) = centre(attr(tag, "bounds")) else {
            continue;
        };
        let class = attr(tag, "class");
        let editable = class.contains("EditText");
        out.push(Node {
            class: class.rsplit('.').next().unwrap_or(class).to_owned(),
            text: take(unescape_xml(attr(tag, "text")).trim(), MAX_FIELD),
            desc: take(unescape_xml(attr(tag, "content-desc")).trim(), MAX_FIELD),
            resource_id: attr(tag, "resource-id").to_owned(),
            x,
            y,
            bounds: attr(tag, "bounds").to_owned(),
            clickable: attr(tag, "clickable") == "true" || editable,
            editable,
            focused: attr(tag, "focused") == "true",
            checked: attr(tag, "checked") == "true",
            password: attr(tag, "password") == "true",
            enabled: attr(tag, "enabled") != "false",
        });
    }
    out
}

fn take(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// One rendered node: `[3] Button "Yes" id=… (540,1200) [clickable]`.
fn line(i: usize, n: &Node) -> String {
    let mut s = format!("[{i}] {}", n.class);
    if !n.text.is_empty() {
        s.push_str(&format!(" \"{}\"", n.text));
    }
    if !n.desc.is_empty() {
        s.push_str(&format!(" desc=\"{}\"", n.desc));
    }
    if !n.resource_id.is_empty() {
        s.push_str(&format!(" id={}", n.resource_id));
    }
    s.push_str(&format!(" ({},{})", n.x, n.y));
    if !n.bounds.is_empty() {
        s.push_str(&format!(" {}", n.bounds));
    }
    let mut flags: Vec<&str> = Vec::new();
    if n.editable {
        flags.push("editable");
    }
    if n.clickable {
        flags.push("clickable");
    }
    if n.focused {
        flags.push("focused");
    }
    if n.checked {
        flags.push("checked");
    }
    if n.password {
        flags.push("password");
    }
    if !flags.is_empty() {
        s.push_str(&format!(" [{}]", flags.join(",")));
    }
    s
}

/// A tree as a numbered list: what the model reads, and what `android_act` acts on.
pub fn render(
    nodes: &[Node],
    foreground: Option<&str>,
    filter: Option<&str>,
    interactive_only: bool,
    serial: &str,
) -> String {
    let f = filter
        .map(|f| f.trim().to_lowercase())
        .filter(|f| !f.is_empty());
    let mut lines: Vec<String> = Vec::new();
    let mut hidden = 0usize;
    for (i, n) in nodes.iter().enumerate() {
        if interactive_only && !n.clickable && !n.editable {
            continue;
        }
        if let Some(f) = &f {
            let hay = format!(
                "{} {} {}",
                n.text.to_lowercase(),
                n.desc.to_lowercase(),
                n.resource_id.to_lowercase()
            );
            if !hay.contains(f.as_str()) {
                continue;
            }
        }
        if lines.len() < MAX_LINES {
            lines.push(line(i, n));
        } else {
            hidden += 1;
        }
    }
    let mut out = format!("LucinaPhone ({serial})");
    match foreground {
        Some(fg) => out.push_str(&format!(" — foreground {fg}")),
        None => out.push_str(" — foreground unknown"),
    }
    out.push_str(&format!(": {} of {} node(s).\n", lines.len(), nodes.len()));
    if lines.is_empty() {
        out.push_str("No node matched. The screen may not have settled, or uiautomator found no idle state; try android_screenshot.");
        return out;
    }
    for l in &lines {
        out.push_str(l);
        out.push('\n');
    }
    if hidden > 0 {
        out.push_str(&format!("[{hidden} more node(s)]\n"));
    }
    out.push_str("Act with android_act: tap_text, tap_id, tap_desc, tap_xy, type_text, key, swipe, wait_text, launch_app, stop_app, list_apps.");
    out
}

/// How an action names the element it wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    Text(String),
    Id(String),
    Desc(String),
}

/// The node an action wants: one exact match, else one unique match. Never a
/// guess, and never the first of several.
pub fn find(nodes: &[Node], want: &Want) -> Result<usize, String> {
    let (needle, kind) = match want {
        Want::Text(t) => (t.trim().to_lowercase(), "text"),
        Want::Id(i) => (i.trim().to_lowercase(), "resource-id"),
        Want::Desc(d) => (d.trim().to_lowercase(), "content-desc"),
    };
    if needle.is_empty() {
        return Err(format!("`{kind}` must not be empty"));
    }
    let field = |n: &Node| match want {
        Want::Text(_) => n.text.to_lowercase(),
        Want::Id(_) => n.resource_id.to_lowercase(),
        Want::Desc(_) => n.desc.to_lowercase(),
    };
    let exact: Vec<usize> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| field(n) == needle)
        .map(|(i, _)| i)
        .collect();
    if exact.len() == 1 {
        return Ok(exact[0]);
    }
    if exact.len() > 1 {
        return Err(format!(
            "{} elements have the {kind} {needle:?}; pass tap_id with the resource-id instead",
            exact.len()
        ));
    }
    let loose: Vec<usize> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| field(n).contains(needle.as_str()))
        .map(|(i, _)| i)
        .collect();
    match loose.len() {
        1 => Ok(loose[0]),
        0 => Err(format!(
            "no element has the {kind} {needle:?} on this screen"
        )),
        n => Err(format!(
            "{n} elements match {needle:?}; pass tap_id with the resource-id instead"
        )),
    }
}

/// Whether a node carries `text` (text, description or resource id).
fn mentions(n: &Node, text: &str) -> bool {
    let t = text.to_lowercase();
    n.text.to_lowercase().contains(t.as_str())
        || n.desc.to_lowercase().contains(t.as_str())
        || n.resource_id.to_lowercase().contains(t.as_str())
}

/// The foreground `package/activity` of a `dumpsys window` output.
pub fn parse_foreground(out: &str) -> Option<String> {
    for line in out.lines() {
        let Some(i) = line.find("u0 ") else {
            continue;
        };
        let rest = &line[i + 3..];
        let tok = rest
            .split(|c: char| c == '}' || c.is_whitespace())
            .next()
            .unwrap_or("");
        if tok.contains('/') && !tok.starts_with('/') && tok.len() <= 200 {
            return Some(tok.to_owned());
        }
    }
    None
}

// ----------------------------------------------------------- notifications

/// One active notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub package: String,
    pub title: String,
    pub text: String,
    pub subtext: String,
    /// `postTime` in milliseconds since the epoch; 0 when the dump said none.
    pub when_ms: i64,
}

/// A dumpsys value: a `String (…)` wrapper gone, a wrapping pair of quotes gone,
/// `\n` and `\t` as text.
fn value(raw: &str) -> String {
    for wrapper in ["String (", "SpannableString (", "CharSequence ("] {
        if let Some(rest) = raw.strip_prefix(wrapper) {
            let mut depth = 1usize;
            for (i, c) in rest.char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            return unescape_dump(&rest[..i]);
                        }
                    }
                    '\n' => return unescape_dump(&rest[..i]),
                    _ => {}
                }
            }
            return unescape_dump(rest.trim_end());
        }
    }
    let bytes = raw.as_bytes();
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'{' | b'[' | b'(' => depth += 1,
            b'}' | b']' | b')' if depth == 0 => break,
            b'}' | b']' | b')' => depth -= 1,
            b',' if depth == 0 && bytes.get(i + 1) == Some(&b' ') => break,
            b'\n' => break,
            _ => {}
        }
        i += 1;
    }
    unescape_dump(&raw[..i])
}

fn unescape_dump(s: &str) -> String {
    let s = s.replace("\\n", " ").replace("\\t", " ");
    let s = s.trim();
    s.strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(s)
        .to_owned()
}

/// A `key=` of a notification block: the first one with a value.
fn field(block: &str, key: &str) -> Option<String> {
    let pat = format!("{key}=");
    let bytes = block.as_bytes();
    let mut at = 0usize;
    while let Some(i) = block[at..].find(pat.as_str()) {
        let start = at + i;
        let before = if start == 0 { b'\n' } else { bytes[start - 1] };
        at = start + pat.len();
        if !matches!(
            before,
            b' ' | b'\t' | b'\n' | b'{' | b',' | b'[' | b'(' | b':'
        ) {
            continue;
        }
        let v = value(&block[at..]);
        if !v.trim().is_empty() {
            return Some(v);
        }
    }
    None
}

/// The package of a notification block: `pkg=com.whatsapp`, one token, and a
/// package name at that. A `field()` would run to the end of the line here.
fn pkg_of(block: &str) -> Option<String> {
    let bytes = block.as_bytes();
    let mut at = 0usize;
    while let Some(i) = block[at..].find("pkg=") {
        let start = at + i;
        let before = if start == 0 { b'\n' } else { bytes[start - 1] };
        at = start + 4;
        if !matches!(
            before,
            b' ' | b'\t' | b'\n' | b'{' | b',' | b'[' | b'(' | b':'
        ) {
            continue;
        }
        let tok: String = block[at..]
            .chars()
            .take_while(|c| !c.is_whitespace() && !matches!(c, ')' | ',' | ':'))
            .collect();
        if tok.len() <= 128 && tok.contains('.') {
            return Some(tok);
        }
    }
    None
}

/// Slice `dumpsys notification` to the active notification records only,
/// stopping before historical, archived, recent, or snoozed sections so
/// dismissed notifications are never reported as active (LS-R070 F8).
///
/// On LineageOS/Waydroid, header lines like `mArchive=Archive (0 notifications)`
/// and `Snoozed notifications:` appear near the top *before* any
/// `NotificationRecord` or `Notification List:`. Prefer starting at
/// `Notification List:` when present, and only cut at a stop header after an
/// active record or `Notification List:` header has been entered.
fn active_notifications_slice(dump: &str) -> &str {
    const STOP_HEADERS: &[&str] = &[
        "historical",
        "archived",
        "recent",
        "snoozed",
        "notification history",
        "marchive",
        "mhistory",
        "ranking config",
        "notification preferences",
        "aggregate stats",
    ];
    let slice = match dump.find("Notification List:") {
        Some(pos) => &dump[pos + "Notification List:".len()..],
        None => dump,
    };
    let in_active_by_header = dump.contains("Notification List:");
    let mut seen_record = in_active_by_header;
    let mut offset = 0usize;
    for line in slice.split_inclusive('\n') {
        if line.contains("NotificationRecord") {
            seen_record = true;
        } else if seen_record {
            let trimmed = line.trim_start().to_ascii_lowercase();
            if STOP_HEADERS.iter().any(|h| {
                trimmed.starts_with(h)
                    && matches!(
                        trimmed.as_bytes().get(h.len()),
                        None | Some(b' ' | b':' | b'(' | b'=' | b'\r' | b'\n')
                    )
            }) {
                return &slice[..offset];
            }
        }
        offset += line.len();
    }
    slice
}

/// The active notifications of a `dumpsys notification --noredact` text, newest
/// blocks first as the dump lists them, at most `MAX_NOTES`.
pub fn parse_notifications(dump: &str, max: usize) -> Vec<Note> {
    let active = active_notifications_slice(dump);
    let bounds: Vec<usize> = active
        .match_indices("NotificationRecord")
        .map(|(i, _)| i)
        .collect();
    let mut out: Vec<Note> = Vec::new();
    for (idx, &start) in bounds.iter().enumerate() {
        let end = bounds.get(idx + 1).copied().unwrap_or(active.len());
        let block = &active[start..end];
        let Some(package) = pkg_of(block) else {
            continue;
        };
        let title = field(block, "android.title").unwrap_or_default();
        let text = ["android.text", "android.bigText"]
            .iter()
            .find_map(|k| field(block, k))
            .unwrap_or_default();
        if title.trim().is_empty() && text.trim().is_empty() {
            continue;
        }
        let subtext = field(block, "android.subText").unwrap_or_default();
        let when_ms = ["postTime", "when"]
            .iter()
            .find_map(|k| field(block, k).and_then(|v| v.trim().parse::<i64>().ok()))
            .unwrap_or(0);
        let n = Note {
            package: take(&package, 80),
            title: take(title.trim(), MAX_FIELD),
            text: take(text.trim(), MAX_FIELD),
            subtext: take(subtext.trim(), MAX_FIELD),
            when_ms,
        };
        if !out.contains(&n) && out.len() < max.min(MAX_NOTES) {
            out.push(n);
        }
    }
    out
}

/// Epoch milliseconds as `YYYY-MM-DD HH:MM UTC`, without a date library.
pub fn format_when(ms: i64) -> String {
    if ms <= 0 {
        return "unknown".to_owned();
    }
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (y, m, d) = civil(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rem / 3_600_000,
        (rem / 60_000) % 60
    )
}

/// Days since 1970-01-01 as a civil date (Hinnant's algorithm).
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The notifications as a list the model reads.
pub fn render_notes(notes: &[Note], serial: &str) -> String {
    if notes.is_empty() {
        return format!("LucinaPhone ({serial}): no active notification.");
    }
    let mut out = format!(
        "LucinaPhone ({serial}): {} active notification(s).\n",
        notes.len()
    );
    for n in notes {
        out.push_str(&format!("- {}", n.package));
        if !n.title.is_empty() {
            out.push_str(&format!(" — {}", n.title));
        }
        if !n.text.is_empty() {
            out.push_str(&format!(": {}", n.text));
        }
        if !n.subtext.is_empty() {
            out.push_str(&format!(" ({})", n.subtext));
        }
        if n.when_ms > 0 {
            out.push_str(&format!(" [{}]", format_when(n.when_ms)));
        }
        out.push('\n');
    }
    out
}

// ------------------------------------------------------------------ actions

/// The kinds of action `android_act` takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    /// Tap the element whose text is `text`: exactly one such element, else the only one that contains it.
    TapText,
    /// Tap the element with this resource id.
    TapId,
    /// Tap the element whose content description is `desc`.
    TapDesc,
    /// Tap a pixel of the phone's screen.
    TapXy,
    /// Type `text` into the focused field, or into `target_id`/`target_text`.
    TypeText,
    /// Press `key`.
    Key,
    /// Swipe from (`x1`, `y1`) to (`x2`, `y2`).
    Swipe,
    /// Wait until `text` is on the screen.
    WaitText,
    /// Open `package`.
    LaunchApp,
    /// Force-stop `package`.
    StopApp,
    /// List the installed launcher apps, `filter`ed.
    ListApps,
}

/// One action of `android_act`: a `type` and the fields that type reads. The
/// schema lists every field because which ones matter depends on the type;
/// `check_action` and `plan` ask for a missing one and refuse an out-of-range
/// one, so nothing is guessed and a batch is never half done.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActionArg {
    /// What to do.
    pub r#type: ActionKind,
    /// tap_text, type_text, wait_text: the text to find or to type, 1-500 characters. A space becomes %s for the device.
    #[serde(default)]
    pub text: Option<String>,
    /// tap_id: the resource id, "yes_button" or "com.azure.authenticator:id/yes_button".
    #[serde(default)]
    pub id: Option<String>,
    /// tap_desc: the content description, e.g. "More options".
    #[serde(default)]
    pub desc: Option<String>,
    /// tap_xy: the pixel to tap, 0-4096.
    #[serde(default)]
    pub x: Option<u32>,
    /// tap_xy: the pixel to tap, 0-4096.
    #[serde(default)]
    pub y: Option<u32>,
    /// swipe: where it starts, 0-4096.
    #[serde(default)]
    pub x1: Option<u32>,
    /// swipe: where it starts, 0-4096.
    #[serde(default)]
    pub y1: Option<u32>,
    /// swipe: where it ends, 0-4096.
    #[serde(default)]
    pub x2: Option<u32>,
    /// swipe: where it ends, 0-4096.
    #[serde(default)]
    pub y2: Option<u32>,
    /// swipe: how long it takes, 1-5000 ms (default 300).
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// type_text: type into the element with this resource id instead of the focused one.
    #[serde(default)]
    pub target_id: Option<String>,
    /// type_text: type into the element whose text is this instead of the focused one.
    #[serde(default)]
    pub target_text: Option<String>,
    /// type_text: select what is already in the field first (End, Ctrl+A, DEL), so nothing is prefixed to it.
    #[serde(default)]
    pub clear_first: Option<bool>,
    /// key: BACK, HOME, ENTER, TAB, DEL, APP_SWITCH, MOVE_END, MOVE_HOME, or a numeric keycode.
    #[serde(default)]
    pub key: Option<String>,
    /// wait_text: milliseconds to wait, at most 15000 (default 5000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// launch_app, stop_app: the package, e.g. com.whatsapp.
    #[serde(default)]
    pub package: Option<String>,
    /// list_apps: only the packages containing this, e.g. "whatsapp".
    #[serde(default)]
    pub filter: Option<String>,
}

/// Arguments of `android_act`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActArgs {
    /// 1-20 actions, run in order. Each one is an object with a "type".
    pub actions: Vec<ActionArg>,
    /// Read the screen again at the end and append it (default true).
    #[serde(default)]
    pub return_tree: Option<bool>,
}

/// Arguments of `android_ui_tree`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TreeArgs {
    /// Only the nodes whose text, content description or resource id contains this (case-insensitive).
    #[serde(default)]
    pub filter: Option<String>,
    /// Only clickable and editable nodes (default true).
    #[serde(default)]
    pub interactive_only: Option<bool>,
}

/// Arguments of `android_notifications`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotesArgs {
    /// Only the notifications whose package contains this, e.g. "whatsapp".
    #[serde(default)]
    pub package: Option<String>,
}

/// Which Authenticator `android_mfa` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MfaApp {
    Microsoft,
    Google,
}

/// What `android_mfa` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MfaAction {
    /// Answer a Microsoft Authenticator number-matching prompt.
    ApproveMicrosoft,
    /// Read the 6-digit codes on the screen.
    ReadCodes,
}

/// Arguments of `android_mfa`. There is no field for a password or a seed, and
/// none can be added: `deny_unknown_fields` refuses one.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MfaArgs {
    /// What to do.
    pub action: MfaAction,
    /// For approve_microsoft only: the two digits the phone shows, e.g. "42". Typed into the prompt and never stored or reported.
    #[serde(default)]
    pub code: Option<String>,
    /// For read_codes only: microsoft or google.
    #[serde(default)]
    pub app: Option<MfaApp>,
}

/// A key name or a numeric keycode.
pub fn key_code(key: &str) -> Result<u32, String> {
    let k = key.trim();
    let k = match k.get(..8) {
        Some(head) if head.eq_ignore_ascii_case("KEYCODE_") => &k[8..],
        _ => k,
    };
    if let Some((_, code)) = KEYWORDS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(k))
    {
        return Ok(*code);
    }
    let n: u32 = k.parse().map_err(|_| {
        format!(
            "`key` is {} or a numeric keycode",
            KEYWORDS
                .iter()
                .map(|(n, _)| *n)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    if (1..=290).contains(&n) {
        Ok(n)
    } else {
        Err(format!("keycode {n} is not an Android keycode (1-290)"))
    }
}

/// Text quoted for the device shell: single quotes, and every `'` inside them
/// closed, escaped and reopened. Nothing else in the argument is ever a
/// metacharacter, so a typed text can never run a command.
pub fn sh_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str(r"'\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Text for `adb shell input text`: no control characters, spaces as `%s`, and
/// quoted for the device shell.
pub fn adb_text(text: &str) -> String {
    let t: String = text
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| {
            if c == ' ' {
                "%s".to_owned()
            } else {
                c.to_string()
            }
        })
        .collect();
    sh_quote(&t)
}

/// One adb call with a device script.
fn adb_call(serial: &str, script: &str) -> String {
    format!("{ADB} -s {serial} shell {}", sh_quote(script))
}

/// What one action does: a line of the device shell script, an app operation of
/// its own, or a wait.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// One line of the device shell script, and what to tell the model.
    Device { script: String, say: String },
    /// An app operation: its own round-trip.
    App(AppOp),
    /// Poll the screen until `text` shows up.
    Wait { text: String, timeout: Duration },
}

/// The app operations of `android_act`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppOp {
    Launch(String),
    Stop(String),
    List(Option<String>),
}

/// Whether an action needs the tree read first.
fn needs_tree(action: &ActionArg) -> bool {
    match action.r#type {
        ActionKind::TapText | ActionKind::TapId | ActionKind::TapDesc => true,
        ActionKind::TypeText => action.target_id.is_some() || action.target_text.is_some(),
        _ => false,
    }
}

/// A field its type needs.
fn need<'a, T>(field: &str, v: &'a Option<T>) -> Result<&'a T, String> {
    v.as_ref()
        .ok_or_else(|| format!("`{field}` is required for this action"))
}

/// What an action does, with its element looked up in `nodes`. Every lookup
/// happens here, before anything is touched, so a batch is never half done.
pub fn plan(action: &ActionArg, nodes: &[Node]) -> Result<Step, String> {
    Ok(match action.r#type {
        ActionKind::TapText => {
            let i = find(nodes, &Want::Text(need("text", &action.text)?.clone()))?;
            let n = &nodes[i];
            Step::Device {
                script: format!("input tap {} {}", n.x, n.y),
                say: format!("tapped \"{}\" at ({},{})", n.text, n.x, n.y),
            }
        }
        ActionKind::TapId => {
            let i = find(nodes, &Want::Id(need("id", &action.id)?.clone()))?;
            let n = &nodes[i];
            Step::Device {
                script: format!("input tap {} {}", n.x, n.y),
                say: format!("tapped {} at ({},{})", n.resource_id, n.x, n.y),
            }
        }
        ActionKind::TapDesc => {
            let i = find(nodes, &Want::Desc(need("desc", &action.desc)?.clone()))?;
            let n = &nodes[i];
            Step::Device {
                script: format!("input tap {} {}", n.x, n.y),
                say: format!("tapped \"{}\" at ({},{})", n.desc, n.x, n.y),
            }
        }
        ActionKind::TapXy => {
            let x = *need("x", &action.x)?;
            let y = *need("y", &action.y)?;
            Step::Device {
                script: format!("input tap {x} {y}"),
                say: format!("tapped ({x},{y})"),
            }
        }
        ActionKind::TypeText => {
            let text = need("text", &action.text)?.clone();
            let mut script = String::new();
            let mut say = "typed into the focused field".to_owned();
            if let Some(id) = &action.target_id {
                let i = find(nodes, &Want::Id(id.clone()))?;
                let n = &nodes[i];
                script.push_str(&format!("input tap {} {}; ", n.x, n.y));
                say = format!("focused {} and typed", n.resource_id);
            } else if let Some(t) = &action.target_text {
                let i = find(nodes, &Want::Text(t.clone()))?;
                let n = &nodes[i];
                script.push_str(&format!("input tap {} {}; ", n.x, n.y));
                say = format!("focused \"{}\" and typed", n.text);
            }
            if action.clear_first.unwrap_or(false) {
                // End, then select-all, then delete: never a prefix of what was there.
                script.push_str(
                    "input keyevent 123; input keycombination 113 29; input keyevent 67; ",
                );
            }
            script.push_str(&format!("input text {}", adb_text(&text)));
            Step::Device { script, say }
        }
        ActionKind::Key => {
            let code = key_code(need("key", &action.key)?)?;
            Step::Device {
                script: format!("input keyevent {code}"),
                say: format!("pressed key {code}"),
            }
        }
        ActionKind::Swipe => {
            let x1 = *need("x1", &action.x1)?;
            let y1 = *need("y1", &action.y1)?;
            let x2 = *need("x2", &action.x2)?;
            let y2 = *need("y2", &action.y2)?;
            let ms = action.duration_ms.unwrap_or(300).clamp(1, MAX_SWIPE_MS);
            Step::Device {
                script: format!("input swipe {x1} {y1} {x2} {y2} {ms}"),
                say: format!("swiped ({x1},{y1}) to ({x2},{y2}) in {ms} ms"),
            }
        }
        ActionKind::WaitText => Step::Wait {
            text: need("text", &action.text)?.clone(),
            timeout: Duration::from_millis(action.timeout_ms.unwrap_or(5_000).min(MAX_WAIT_MS)),
        },
        ActionKind::LaunchApp => {
            Step::App(AppOp::Launch(need("package", &action.package)?.clone()))
        }
        ActionKind::StopApp => Step::App(AppOp::Stop(need("package", &action.package)?.clone())),
        ActionKind::ListApps => Step::App(AppOp::List(action.filter.clone())),
    })
}

/// The installed launcher apps of a `cmd package query-activities` output.
pub fn app_list(out: &str, filter: Option<&str>) -> Vec<String> {
    let f = filter.map(str::to_lowercase);
    let mut apps: Vec<String> = out
        .lines()
        .map(|l| l.trim().split('/').next().unwrap_or("").trim())
        .filter(|p| p.contains('.') && !p.contains(' '))
        .filter(|p| match &f {
            Some(f) => p.to_lowercase().contains(f.as_str()),
            None => true,
        })
        .map(str::to_owned)
        .collect();
    apps.sort();
    apps.dedup();
    apps.truncate(MAX_LINES);
    apps
}

fn short_text(field: &str, s: &str, max: usize) -> Result<String, ToolError> {
    let t = s.trim();
    if t.is_empty() {
        return Err(bad(format!("`{field}` must not be empty")));
    }
    if t.chars().count() > max {
        return Err(bad(format!("`{field}` is longer than {max} characters")));
    }
    if t.chars().any(|c| c.is_control()) {
        return Err(bad(format!("`{field}` contains control characters")));
    }
    Ok(t.to_owned())
}

/// A coordinate field its type needs, and one that is on the screen.
fn coord(field: &str, v: Option<u32>) -> Result<(), ToolError> {
    match v {
        Some(v) if v <= MAX_COORD => Ok(()),
        Some(_) => Err(bad(format!("`{field}` is at most {MAX_COORD}"))),
        None => Err(bad(format!("`{field}` is required for this action"))),
    }
}

/// A text field its type needs: there, short enough, and no control characters.
fn short(field: &str, v: &Option<String>, max: usize) -> Result<(), ToolError> {
    let s = need(field, v).map_err(refuse)?;
    short_text(field, s, max).map(|_| ())
}

/// Every action is checked before the first one runs.
fn check_action(action: &ActionArg) -> Result<(), ToolError> {
    match action.r#type {
        ActionKind::TapText => short("text", &action.text, 200),
        ActionKind::TapId => short("id", &action.id, 200),
        ActionKind::TapDesc => short("desc", &action.desc, 200),
        ActionKind::TapXy => {
            coord("x", action.x)?;
            coord("y", action.y)
        }
        ActionKind::TypeText => {
            short("text", &action.text, 500)?;
            if action.target_id.is_some() {
                short("target_id", &action.target_id, 200)?;
            }
            if action.target_text.is_some() {
                short("target_text", &action.target_text, 200)?;
            }
            Ok(())
        }
        ActionKind::Key => key_code(need("key", &action.key).map_err(refuse)?)
            .map(|_| ())
            .map_err(refuse),
        ActionKind::Swipe => {
            coord("x1", action.x1)?;
            coord("y1", action.y1)?;
            coord("x2", action.x2)?;
            coord("y2", action.y2)
        }
        ActionKind::WaitText => {
            short("text", &action.text, 200)?;
            if action.timeout_ms.is_some_and(|t| t > MAX_WAIT_MS) {
                return Err(bad(format!("`timeout_ms` is at most {MAX_WAIT_MS}")));
            }
            Ok(())
        }
        ActionKind::LaunchApp | ActionKind::StopApp => {
            let package = need("package", &action.package).map_err(refuse)?;
            if !package_ok(package) {
                return Err(bad(
                    "`package` is an Android package name like com.whatsapp",
                ));
            }
            Ok(())
        }
        ActionKind::ListApps => match &action.filter {
            Some(f) => short_text("filter", f, 64).map(|_| ()),
            None => Ok(()),
        },
    }
}

// --------------------------------------------------------------------- mfa

/// A two-digit number-matching code: exactly two ASCII digits.
pub fn two_digits(s: &str) -> Option<&str> {
    let t = s.trim();
    (t.len() == 2 && t.bytes().all(|b| b.is_ascii_digit())).then_some(t)
}

/// The six digits of a TOTP code, spaces and dashes ignored.
pub fn totp(s: &str) -> Option<String> {
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    (digits.len() == 6).then_some(digits)
}

/// An account label: text with an `@` in it.
pub fn account_label(s: &str) -> Option<String> {
    let t = s.trim();
    (t.contains('@') && t.chars().count() <= MAX_FIELD).then(|| take(t, MAX_FIELD))
}

/// The visible TOTP codes, each with the account label above it.
pub fn totp_codes(nodes: &[Node]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut account = String::new();
    for n in nodes {
        if let Some(a) = account_label(&n.text).or_else(|| account_label(&n.desc)) {
            account = a;
        }
        for s in [&n.text, &n.desc] {
            if let Some(code) = totp(s) {
                if !out.iter().any(|(c, _)| *c == code) {
                    out.push((code, account.clone()));
                }
                break;
            }
        }
    }
    out.truncate(MAX_NOTES);
    out
}

fn is_yes(s: &str) -> bool {
    s.trim().eq_ignore_ascii_case("yes")
}

fn says(s: &str, word: &str) -> bool {
    s.to_lowercase().contains(word)
}

/// The Yes button of a number-matching prompt: an exact "Yes" first, then any
/// clickable element that says yes or approve.
fn yes_button(nodes: &[Node]) -> Option<&Node> {
    nodes
        .iter()
        .find(|n| n.enabled && (is_yes(&n.text) || is_yes(&n.desc)))
        .or_else(|| {
            nodes.iter().find(|n| {
                n.enabled
                    && n.clickable
                    && (says(&n.text, "yes") || says(&n.text, "approve") || says(&n.desc, "yes"))
            })
        })
}

/// The number-matching prompt's input field: an editable node on a screen that
/// asks for the number, or that has a Yes and a No button.
fn prompt(nodes: &[Node]) -> Option<&Node> {
    let asks = nodes.iter().any(|n| {
        let t = format!("{} {}", n.text.to_lowercase(), n.desc.to_lowercase());
        t.contains("number") || t.contains("match") || t.contains("code")
    });
    let buttons = nodes
        .iter()
        .filter(|n| is_yes(&n.text) || is_yes(&n.desc))
        .count();
    if !asks && buttons < 2 {
        return None;
    }
    nodes.iter().find(|n| n.editable && n.enabled)
}

// ------------------------------------------------------------------ driving

/// One bash round-trip on the Android sandbox, through the same authenticated
/// `/v1/computer/call` the `android_bash` tool uses.
async fn run_command(t: &Tools<'_>, command: &str, timeout: u64) -> Result<String, ToolError> {
    let body = json!({
        "sandbox": SANDBOX,
        "op": "bash",
        "command": command,
        "timeoutSecs": timeout.clamp(1, 110),
    });
    let v = t
        .computer_req(Method::POST, "/v1/computer/call", Some(&body))
        .await?;
    Ok(v["text"].as_str().unwrap_or("").to_owned())
}

/// The phone these tools may address: `LUCINA_ANDROID_ADB_SERIAL` (default
/// [`DEFAULT_SERIAL`]), checked against what is really connected. The serial is
/// named in every adb invocation, so a phone that is down is refused rather than
/// quietly replaced by whatever else adb happens to see.
async fn target(t: &Tools<'_>) -> Result<String, ToolError> {
    let configured = std::env::var(SERIAL_ENV)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_SERIAL.to_owned());
    let out = run_command(t, &guard_command(Some(&configured)), 20).await?;
    resolve(Some(&configured), &out).map_err(|e| bad(e.why()))
}

/// The screen: its nodes and its foreground `package/activity`.
async fn dump_tree(t: &Tools<'_>, serial: &str) -> Result<(Vec<Node>, Option<String>), ToolError> {
    let out = run_command(t, &dump_command(serial), 40).await?;
    if out.contains(M_DUMP_FAIL) {
        // A dump that failed left the file of an older screen behind, at worst:
        // the tree is refused here rather than read back as if it were now.
        let why = after(&out, M_DUMP_FAIL);
        let why = if why.is_empty() {
            "the phone gave no reason".to_owned()
        } else {
            clip(why)
        };
        return Err(bad(format!(
            "LucinaPhone ({serial}): `uiautomator dump` wrote no window tree ({why}), so the screen was not read and nothing was acted on. The phone may be asleep or busy; try android_screenshot."
        )));
    }
    Ok((
        parse_nodes(after(&out, M_DUMP)),
        parse_foreground(after(&out, M_FOCUS)),
    ))
}

/// The tree of the screen as it is now: the one `cached` holds when nothing has
/// changed the screen since it was dumped, and a fresh dump otherwise (LS-R070
/// F4) — an element is never tapped at the coordinates of a screen that is gone.
async fn tree_for<'a>(
    t: &Tools<'_>,
    serial: &str,
    cached: &'a mut Option<Vec<Node>>,
) -> Result<&'a [Node], ToolError> {
    if cached.is_none() {
        *cached = Some(dump_tree(t, serial).await?.0);
    }
    Ok(cached.as_deref().unwrap_or(&[]))
}

/// The dump command: the tree, then the foreground activity, each section
/// echoed as a marker so the one round-trip can be told apart.
///
/// The file is removed *before* `uiautomator dump` and its own marker is checked
/// before a single byte of it is read back: a dump that fails leaves the file of
/// the previous screen where it is, and that stale XML must never pass for the
/// screen the phone shows now. `pkill` is gone: it matched its own shell command
/// line, and the dump of another call running at the same time.
fn dump_command(serial: &str) -> String {
    let clean = adb_call(serial, &format!("rm -f {DUMP}"));
    let dump = adb_call(serial, &format!("timeout 12 uiautomator dump {DUMP}"));
    let cat = format!("{ADB} -s {serial} exec-out cat {DUMP} 2>/dev/null");
    let focus = adb_call(
        serial,
        "dumpsys window 2>/dev/null | grep -E 'mCurrentFocus|mFocusedApp' | head -3",
    );
    let tree = format!(
        "{clean} >/dev/null 2>&1; d=$({dump} 2>&1); case \"$d\" in *'dumped to:'*) {cat};; *) echo {M_DUMP_FAIL} \"$d\";; esac; {clean} >/dev/null 2>&1"
    );
    format!("echo {M_DUMP}; {tree}; echo {M_FOCUS}; {focus}")
}

/// Open an app: its main launcher activity, resolved on the phone.
async fn launch(t: &Tools<'_>, serial: &str, package: &str) -> Result<(), ToolError> {
    if !package_ok(package) {
        return Err(bad(
            "`package` is an Android package name like com.whatsapp",
        ));
    }
    let script = format!(
        "cmd package resolve-activity --brief -c android.intent.category.LAUNCHER {} | tail -1",
        sh_quote(package)
    );
    let out = run_command(t, &adb_call(serial, &script), 20).await?;
    let activity = out
        .lines()
        .map(str::trim)
        .rfind(|l| l.contains('/'))
        .unwrap_or("")
        .to_owned();
    if !component_ok(&activity) {
        return Err(bad(format!(
            "{package} has no launcher activity on the phone"
        )));
    }
    run_command(
        t,
        &adb_call(serial, &format!("am start -n {}", sh_quote(&activity))),
        20,
    )
    .await?;
    // Let the launch animation end before the screen is read again.
    tokio::time::sleep(Duration::from_millis(800)).await;
    Ok(())
}

/// Run the actions that piled up in one round-trip.
async fn flush(t: &Tools<'_>, serial: &str, pending: &mut String) -> Result<(), ToolError> {
    if pending.is_empty() {
        return Ok(());
    }
    let script = std::mem::take(pending);
    run_command(t, &adb_call(serial, &script), 40).await?;
    Ok(())
}

/// Poll the screen until `text` shows up, at most `MAX_POLLS` times.
const MAX_POLLS: u32 = 8;

async fn wait_for_text(
    t: &Tools<'_>,
    serial: &str,
    text: &str,
    timeout: Duration,
) -> Result<Option<Vec<Node>>, ToolError> {
    let deadline = Instant::now() + timeout;
    for _ in 0..MAX_POLLS {
        let (nodes, _) = dump_tree(t, serial).await?;
        if nodes.iter().any(|n| mentions(n, text)) {
            return Ok(Some(nodes));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
    Ok(None)
}

// ------------------------------------------------------------------- tools

/// The four LucinaPhone tools, dispatched by name from `crate::computer`.
pub(crate) async fn run(
    t: &Tools<'_>,
    name: &str,
    args: &JsonObject,
) -> Result<Vec<ContentBlock>, ToolError> {
    match name {
        "android_ui_tree" => ui_tree(t, args).await,
        "android_act" => act(t, args).await,
        "android_notifications" => notifications(t, args).await,
        "android_mfa" => mfa(t, args).await,
        _ => Err(bad(format!("unknown tool {name}"))),
    }
}

/// `android_ui_tree`: the phone's own widgets, numbered, with the foreground app.
async fn ui_tree(t: &Tools<'_>, args: &JsonObject) -> Result<Vec<ContentBlock>, ToolError> {
    let a: TreeArgs = parse(args)?;
    let serial = target(t).await?;
    let (nodes, foreground) = dump_tree(t, &serial).await?;
    let text = render(
        &nodes,
        foreground.as_deref(),
        a.filter.as_deref(),
        a.interactive_only.unwrap_or(true),
        &serial,
    );
    Ok(vec![ContentBlock::text(clip(&text))])
}

/// `android_act`: a batch of deterministic actions. Arguments are validated
/// upfront, consecutive pure-device commands are batched in one round-trip with
/// a brief settle, and any tree-dependent action after a screen-mutating step
/// flushes pending input and dumps a fresh tree (LS-R070 F4).
async fn act(t: &Tools<'_>, args: &JsonObject) -> Result<Vec<ContentBlock>, ToolError> {
    let a: ActArgs = parse(args)?;
    if a.actions.is_empty() || a.actions.len() > MAX_ACTIONS {
        return Err(bad(format!(
            "`actions` takes 1-{MAX_ACTIONS} actions in one call"
        )));
    }
    for (i, action) in a.actions.iter().enumerate() {
        check_action(action).map_err(|e| bad(format!("action {}: {}", i + 1, e.0)))?;
    }
    let serial = target(t).await?;
    let mut cached: Option<Vec<Node>> = None;
    let mut report: Vec<String> = Vec::new();
    let mut pending = String::new();
    for (i, action) in a.actions.iter().enumerate() {
        let step = if needs_tree(action) {
            if !pending.is_empty() {
                flush(t, &serial, &mut pending).await?;
                cached = None;
            }
            let nodes = tree_for(t, &serial, &mut cached).await?;
            plan(action, nodes).map_err(|e| bad(format!("action {}: {e}", i + 1)))?
        } else {
            plan(action, &[]).map_err(|e| bad(format!("action {}: {e}", i + 1)))?
        };
        match step {
            Step::Device { script, say } => {
                if !pending.is_empty() {
                    pending.push_str("; ");
                    pending.push_str(SETTLE);
                    pending.push_str("; ");
                }
                pending.push_str(&script);
                cached = None;
                report.push(format!("{}. {say}", i + 1));
            }
            Step::App(AppOp::Launch(package)) => {
                flush(t, &serial, &mut pending).await?;
                launch(t, &serial, &package).await?;
                cached = None;
                report.push(format!("{}. opened {package}", i + 1));
            }
            Step::App(AppOp::Stop(package)) => {
                flush(t, &serial, &mut pending).await?;
                run_command(
                    t,
                    &adb_call(&serial, &format!("am force-stop {}", sh_quote(&package))),
                    20,
                )
                .await?;
                cached = None;
                report.push(format!("{}. stopped {package}", i + 1));
            }
            Step::App(AppOp::List(filter)) => {
                flush(t, &serial, &mut pending).await?;
                let out = run_command(
                    t,
                    &adb_call(
                        &serial,
                        "cmd package query-activities --brief -a android.intent.action.MAIN -c android.intent.category.LAUNCHER",
                    ),
                    25,
                )
                .await?;
                let apps = app_list(&out, filter.as_deref());
                report.push(format!(
                    "{}. {} installed app(s): {}",
                    i + 1,
                    apps.len(),
                    apps.join(", ")
                ));
            }
            Step::Wait { text, timeout } => {
                flush(t, &serial, &mut pending).await?;
                let found = wait_for_text(t, &serial, &text, timeout).await?;
                let seen = found.is_some();
                cached = found;
                report.push(if seen {
                    format!("{}. \"{text}\" is on the screen", i + 1)
                } else {
                    format!(
                        "{}. \"{}\" did not show up within {} s",
                        i + 1,
                        text,
                        timeout.as_secs()
                    )
                });
            }
        }
    }
    flush(t, &serial, &mut pending).await?;
    let mut out = format!("LucinaPhone ({serial}): {} action(s).\n", a.actions.len());
    out.push_str(&report.join("\n"));
    if a.return_tree.unwrap_or(true) {
        let (nodes, foreground) = dump_tree(t, &serial).await?;
        out.push('\n');
        out.push_str(&render(&nodes, foreground.as_deref(), None, true, &serial));
    }
    Ok(vec![ContentBlock::text(clip(&out))])
}

/// `android_notifications`: what is on the phone's lock screen and in its shade.
async fn notifications(t: &Tools<'_>, args: &JsonObject) -> Result<Vec<ContentBlock>, ToolError> {
    let a: NotesArgs = parse(args)?;
    let filter = a
        .package
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_lowercase);
    let serial = target(t).await?;
    let out = run_command(t, &adb_call(&serial, "dumpsys notification --noredact"), 30).await?;
    let mut notes = parse_notifications(&out, MAX_NOTES);
    if let Some(f) = &filter {
        notes.retain(|n| n.package.to_lowercase().contains(f.as_str()));
    }
    Ok(vec![ContentBlock::text(clip(&render_notes(
        &notes, &serial,
    )))])
}

/// `android_mfa`: Microsoft Authenticator number matching, and TOTP reading.
async fn mfa(t: &Tools<'_>, args: &JsonObject) -> Result<Vec<ContentBlock>, ToolError> {
    let a: MfaArgs = parse(args)?;
    match a.action {
        MfaAction::ApproveMicrosoft => {
            if a.app.is_some() {
                return Err(bad("`app` is for read_codes"));
            }
            let code = a
                .code
                .as_deref()
                .and_then(two_digits)
                .ok_or_else(|| bad("`code` is the two digits the phone shows, e.g. \"42\""))?;
            approve_microsoft(t, code).await
        }
        MfaAction::ReadCodes => {
            if a.code.is_some() {
                return Err(bad("`code` is for approve_microsoft"));
            }
            let app = a
                .app
                .ok_or_else(|| bad("`app` is microsoft or google for read_codes"))?;
            read_codes(t, app).await
        }
    }
}

/// Verify the expected Authenticator app is actually in the foreground before
/// typing a 2-digit approval code or scraping 6-digit codes (LS-R070 F5).
fn check_foreground(
    serial: &str,
    foreground: Option<&str>,
    expected_pkg: &str,
) -> Result<(), ToolError> {
    let ok = foreground.is_some_and(|f| {
        f.starts_with(expected_pkg)
            && matches!(f.as_bytes().get(expected_pkg.len()), None | Some(b'/'))
    });
    if ok {
        return Ok(());
    }
    let seen = foreground.unwrap_or("unknown");
    Err(bad(format!(
        "LucinaPhone ({serial}): expected {expected_pkg} in the foreground, but saw {seen} — refused to act so nothing is typed into or read from another app."
    )))
}

/// Derive an on-screen vertical pull-to-refresh swipe `(x, y1, x, y2)` from the
/// parsed tree's bounds, falling back to `(270, 300) -> (270, 720)` when no
/// bounds are available (LS-R070 F6).
fn pull_refresh_swipe(nodes: &[Node]) -> (i32, i32, i32, i32) {
    let mut max_x = 0i32;
    let mut max_y = 0i32;
    for n in nodes {
        let nums: Vec<i32> = n
            .bounds
            .split(|c: char| !c.is_ascii_digit() && c != '-')
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse().ok())
            .collect();
        if nums.len() == 4 {
            max_x = max_x.max(nums[2]);
            max_y = max_y.max(nums[3]);
        }
    }
    if max_x < 40 || max_y < 80 {
        return (270, 300, 270, 720);
    }
    let mid_x = (max_x / 2).clamp(1, max_x - 1);
    let y1 = (max_y / 4).clamp(1, max_y - 2);
    let y2 = (max_y * 3 / 5).clamp(y1 + 1, max_y - 1);
    (mid_x, y1, mid_x, y2)
}

/// Answer a Microsoft Authenticator number-matching prompt: the code is typed
/// into the prompt and never reported, logged or stored.
async fn approve_microsoft(t: &Tools<'_>, code: &str) -> Result<Vec<ContentBlock>, ToolError> {
    let serial = target(t).await?;
    launch(t, &serial, MS_AUTHENTICATOR).await?;
    let (mut nodes, mut foreground) = dump_tree(t, &serial).await?;
    check_foreground(&serial, foreground.as_deref(), MS_AUTHENTICATOR)?;
    let asks = prompt(&nodes).is_some();
    if !asks {
        // Number matching is a dialog; one on-screen pull-to-refresh brings it up.
        let (x1, y1, x2, y2) = pull_refresh_swipe(&nodes);
        run_command(
            t,
            &adb_call(&serial, &format!("input swipe {x1} {y1} {x2} {y2} 600")),
            20,
        )
        .await?;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        (nodes, foreground) = dump_tree(t, &serial).await?;
        check_foreground(&serial, foreground.as_deref(), MS_AUTHENTICATOR)?;
    }
    let Some(field) = prompt(&nodes) else {
        return Ok(vec![ContentBlock::text(format!(
            "LucinaPhone ({serial}): no Microsoft Authenticator number-matching prompt is on the screen, so nothing was approved. Read the screen with android_ui_tree before trying again."
        ))]);
    };
    let (fx, fy) = (field.x, field.y);
    let mut script = format!("input tap {fx} {fy}; input text {}", adb_text(code));
    match yes_button(&nodes) {
        Some(yes) => script.push_str(&format!("; input tap {} {}", yes.x, yes.y)),
        // No Yes button in the tree: Enter submits the dialog.
        None => script.push_str("; input keyevent 66"),
    }
    run_command(t, &adb_call(&serial, &script), 30).await?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let after = dump_tree(t, &serial).await?.0;
    let text = if prompt(&after).is_none() {
        format!("LucinaPhone ({serial}): the Microsoft Authenticator prompt is answered and gone from the screen.")
    } else {
        format!("LucinaPhone ({serial}): the code was typed, but a prompt is still on the screen — read it with android_ui_tree before answering again.")
    };
    Ok(vec![ContentBlock::text(text)])
}

/// Read the 6-digit codes of an Authenticator app.
async fn read_codes(t: &Tools<'_>, app: MfaApp) -> Result<Vec<ContentBlock>, ToolError> {
    let serial = target(t).await?;
    let package = match app {
        MfaApp::Microsoft => MS_AUTHENTICATOR,
        MfaApp::Google => GOOGLE_AUTHENTICATOR,
    };
    launch(t, &serial, package).await?;
    let (nodes, foreground) = dump_tree(t, &serial).await?;
    check_foreground(&serial, foreground.as_deref(), package)?;
    let codes = totp_codes(&nodes);
    if codes.is_empty() {
        return Ok(vec![ContentBlock::text(format!(
            "LucinaPhone ({serial}): no 6-digit code is visible in {package}; the app may be locked. Read the screen with android_ui_tree."
        ))]);
    }
    let mut out = format!(
        "LucinaPhone ({serial}): {} code(s) in {package}.\n",
        codes.len()
    );
    for (code, account) in &codes {
        let line = if account.is_empty() {
            format!("- {code}\n")
        } else {
            format!("- {code} ({account})\n")
        };
        out.push_str(&line);
    }
    Ok(vec![ContentBlock::text(clip(&out))])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Microsoft Authenticator number-matching prompt, as `uiautomator dump` writes it.
    const PROMPT: &str = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
<hierarchy rotation="0">
  <node index="0" text="" resource-id="" class="android.widget.FrameLayout" package="com.azure.authenticator" content-desc="" clickable="false" enabled="true" bounds="[0,0][1080,1920]">
    <node index="0" text="Enter the number shown" resource-id="com.azure.authenticator:id/prompt" class="android.widget.TextView" package="com.azure.authenticator" content-desc="" clickable="false" enabled="true" bounds="[80,300][1000,400]" />
    <node index="1" text="" resource-id="com.azure.authenticator:id/code" class="android.widget.EditText" package="com.azure.authenticator" content-desc="" clickable="true" enabled="true" focusable="true" focused="true" password="false" bounds="[100,900][980,1020]" />
    <node index="2" text="Yes" resource-id="com.azure.authenticator:id/yes" class="android.widget.Button" package="com.azure.authenticator" content-desc="" clickable="true" enabled="true" bounds="[80,1100][520,1240]" />
    <node index="3" text="No" resource-id="com.azure.authenticator:id/no" class="android.widget.Button" package="com.azure.authenticator" content-desc="" clickable="true" enabled="true" bounds="[560,1100][1000,1240]" />
    <node index="4" text="" resource-id="com.azure.authenticator:id/list" class="androidx.recyclerview.widget.RecyclerView" package="com.azure.authenticator" content-desc="" clickable="false" enabled="true" bounds="[0,1300][1080,1900]" />
    <node index="5" text="" resource-id="" class="android.widget.FrameLayout" package="com.azure.authenticator" content-desc="" clickable="false" enabled="true" bounds="[0,0][0,0]" />
  </node>
</hierarchy>"#;

    /// An Authenticator's code list: an account, then its code.
    const CODES: &str = r#"<hierarchy rotation="0">
  <node index="0" text="nez@example.com" resource-id="com.azure.authenticator:id/account" class="android.widget.TextView" package="com.azure.authenticator" content-desc="" clickable="true" enabled="true" bounds="[40,200][1040,300]" />
  <node index="1" text="123 456" resource-id="com.azure.authenticator:id/code" class="android.widget.TextView" package="com.azure.authenticator" content-desc="" clickable="true" enabled="true" bounds="[40,300][1040,400]" />
  <node index="2" text="Lucina @work" resource-id="" class="android.widget.TextView" package="com.azure.authenticator" content-desc="" clickable="true" enabled="true" bounds="[40,420][1040,520]" />
  <node index="3" text="654789" resource-id="" class="android.widget.TextView" package="com.azure.authenticator" content-desc="" clickable="true" enabled="true" bounds="[40,520][1040,620]" />
  <node index="4" text="12:34" resource-id="" class="android.widget.TextView" package="com.azure.authenticator" content-desc="" clickable="false" enabled="true" bounds="[40,700][1040,760]" />
</hierarchy>"#;

    /// A `dumpsys notification --noredact` text, as the phone writes it.
    const DUMP: &str = "Current Notification Manager (pid 1234)\n \
      NotificationRecord: key=0|com.whatsapp|1|100|null|10033\n \
        pkg=com.whatsapp user=UserHandle{0} id=1 tag=null\n \
        android.title=String (Giuseppe)\n \
        android.text=SpannableString (Ciao, how are you?)\n \
        android.subText=2 new messages\n \
        postTime=1765792260000\n \
      NotificationRecord: key=0|com.google.android.apps.maps|7|1|null|10033\n \
        pkg=com.google.android.apps.maps user=UserHandle{0} id=7 tag=null\n \
        android.title=Traffic on your route\n \
        android.text=Slow down ahead\n \
        postTime=1765792200000\n";

    const DEVICES: &str = "List of devices attached\n\
        192.168.240.112:5555       device product:waydroid_x86_64 model:Nothing_CMF_Phone_1 device:waydroid_x86_64 transport_id:3\n";

    const S20: &str = "List of devices attached\n\
        RF8N40ABCDE device product:gta7ltee model:SM_S711B device:gta7ltee transport_id:1\n";

    fn nodes(xml: &str) -> Vec<Node> {
        parse_nodes(xml)
    }

    #[test]
    fn a_serial_is_a_serial_and_nothing_else() {
        assert!(safe_serial("192.168.240.112:5555"));
        assert!(safe_serial("emulator-5554"));
        assert!(safe_serial("RF8N40ABCDE"));
        assert!(!safe_serial(""));
        assert!(!safe_serial("-s"));
        assert!(!safe_serial("a;b"));
        assert!(!safe_serial("a b"));
        assert!(!safe_serial("$(id)"));
        assert!(!safe_serial(&"a".repeat(129)));
        assert!(package_ok("com.azure.authenticator"));
        assert!(!package_ok("com;x"));
        assert!(component_ok("com.azure.authenticator/.MainActivity"));
        assert!(component_ok("com.whatsapp/com.whatsapp.Main"));
        assert!(!component_ok("com.whatsapp"));
        assert!(!component_ok("com.whatsapp/"));
    }

    #[test]
    fn devices_are_read_out_of_adb() {
        let d = parse_devices(DEVICES);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].serial, "192.168.240.112:5555");
        assert_eq!(d[0].state, "device");
        assert_eq!(d[0].model, "Nothing_CMF_Phone_1");
        assert!(parse_devices("List of devices attached\n\n").is_empty());
        assert!(parse_devices(
            "* daemon not running; starting now at tcp:5037\nList of devices attached\n"
        )
        .is_empty());
    }

    /// The whole point of LS-C022's safety rule: the Waydroid phone is driven,
    /// the owner's s20 is never addressed, and nothing is guessed.
    #[test]
    fn only_lucinas_phone_is_ever_addressed() {
        let props = "Nothing_CMF_Phone_1\nNothing\n";
        let guard = format!("{DEVICES}{M_PROPS}\n{props}");
        assert_eq!(
            resolve(Some(DEFAULT_SERIAL), &guard).unwrap(),
            "192.168.240.112:5555"
        );
        // A serial that is not connected is refused, not fallen back from.
        assert_eq!(
            resolve(Some("192.168.240.99:5555"), &guard),
            Err(TargetError::NotConnected("192.168.240.99:5555".to_owned()))
        );
        // A Samsung on the same adb server is refused by its model.
        let samsung = format!("{S20}{M_PROPS}\nSM-S711B\nsamsung\n");
        assert_eq!(
            resolve(Some("RF8N40ABCDE"), &samsung),
            Err(TargetError::NotPhone("SM-S711B".to_owned()))
        );
        // The configured serial is what decides, even with two phones plugged in.
        let two = format!(
            "List of devices attached\n\
             192.168.240.112:5555 device product:waydroid model:Nothing_CMF_Phone_1\n\
             RF8N40ABCDE device product:gta7ltee model:SM_S711B\n{M_PROPS}\n{props}"
        );
        assert_eq!(resolve(Some(DEFAULT_SERIAL), &two).unwrap(), DEFAULT_SERIAL);
        assert_eq!(resolve(None, &two).unwrap(), DEFAULT_SERIAL);
        // Without a configured serial: one phone is taken, two are refused.
        assert_eq!(resolve(None, DEVICES).unwrap(), "192.168.240.112:5555");
        let twin = "List of devices attached\n\
             192.168.240.112:5555 device product:waydroid model:Nothing_CMF_Phone_1\n\
             192.168.240.113:5555 device product:waydroid model:Nothing_CMF_Phone_1\n";
        assert_eq!(
            resolve(None, twin),
            Err(TargetError::Ambiguous(vec![
                "192.168.240.112:5555".to_owned(),
                "192.168.240.113:5555".to_owned()
            ]))
        );
        // Nothing connected, nothing authorized, and a serial that is not a serial.
        assert_eq!(
            resolve(None, "List of devices attached\n"),
            Err(TargetError::NoDevices)
        );
        assert_eq!(
            resolve(Some(DEFAULT_SERIAL), "List of devices attached\n"),
            Err(TargetError::NotConnected(DEFAULT_SERIAL.to_owned()))
        );
        assert_eq!(
            resolve(
                Some("192.168.240.112:5555"),
                "List of devices attached\n192.168.240.112:5555 unauthorized\n"
            ),
            Err(TargetError::NotReady)
        );
        assert!(matches!(
            resolve(Some("a;b"), &guard),
            Err(TargetError::BadSerial(_))
        ));
        // Every refusal says what to do about it, naming the serial it refused.
        let down = TargetError::NotConnected("192.168.240.99:5555".to_owned());
        assert!(down.why().contains("not connected"));
        assert!(down.why().contains("192.168.240.99:5555"));
        assert!(TargetError::Ambiguous(vec!["a".into()])
            .why()
            .contains(SERIAL_ENV));
        assert!(is_lucina_phone("sdk_gphone64_x86_64"));
        assert!(is_other_phone("SM-S711B"));
        assert!(!is_lucina_phone("SM-S711B"));
    }

    /// What a shell makes of a single-quoted argument: the only quoting these
    /// tools use, so a typed text can never become a command.
    fn shell_word(s: &str) -> Option<String> {
        let b = s.as_bytes();
        let mut i = 0usize;
        let mut out: Vec<u8> = Vec::new();
        while i < b.len() {
            match b[i] {
                b'\'' => {
                    i += 1;
                    while i < b.len() && b[i] != b'\'' {
                        out.push(b[i]);
                        i += 1;
                    }
                    if i >= b.len() {
                        return None;
                    }
                    i += 1;
                }
                b'\\' => {
                    i += 1;
                    if i >= b.len() {
                        return None;
                    }
                    out.push(b[i]);
                    i += 1;
                }
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        Some(String::from_utf8(out).unwrap())
    }

    #[test]
    fn quoting_cannot_be_broken_out_of() {
        for text in [
            "hello",
            "a'b",
            "a''b",
            "'; rm -rf / #",
            "$(id)",
            "`id`",
            "a|b;echo c",
            "line\nbreak",
            "  spaced  ",
            "100%",
            "héllo",
        ] {
            let q = sh_quote(text);
            assert!(q.starts_with('\'') && q.ends_with('\''), "{q}");
            assert_eq!(
                shell_word(&q).as_deref(),
                Some(text),
                "{text:?} came back as {:?}",
                shell_word(&q)
            );
        }
        // A device script of its own keeps its quotes through the outer quoting.
        let script = "input text 'a b'; input tap 1 2";
        let call = adb_call("192.168.240.112:5555", script);
        assert!(call.starts_with("adb -s 192.168.240.112:5555 shell '"));
        assert!(call.ends_with("'"));
        assert!(call.contains(r"'\''a b'\''"), "{call}");
        assert!(!call.contains("; rm "), "{call}");
    }

    #[test]
    fn a_tree_is_numbered_and_filtered() {
        let n = nodes(PROMPT);
        assert_eq!(n.len(), 6, "the zero-area node is not a node");
        let prompt_text = n
            .iter()
            .find(|n| n.text.contains("Enter the number"))
            .unwrap();
        assert_eq!(prompt_text.class, "TextView");
        assert!(!prompt_text.clickable);
        let field = n.iter().find(|n| n.editable).unwrap();
        assert_eq!(field.resource_id, "com.azure.authenticator:id/code");
        assert_eq!((field.x, field.y), (540, 960));
        assert_eq!(field.class, "EditText");
        assert!(field.focused);
        let yes = n.iter().find(|n| n.text == "Yes").unwrap();
        assert_eq!((yes.x, yes.y), (300, 1170));
        assert_eq!(yes.bounds, "[80,1100][520,1240]");

        let all = render(
            &n,
            Some("com.azure.authenticator/.MainActivity"),
            None,
            false,
            "s",
        );
        assert!(
            all.contains("foreground com.azure.authenticator/.MainActivity"),
            "{all}"
        );
        assert!(all.contains("[2] EditText"), "{all}");
        assert!(all.contains("editable"), "{all}");
        let interactive = render(&n, None, None, true, "s");
        assert!(!interactive.contains("TextView"), "{interactive}");
        assert!(
            interactive.contains("id=com.azure.authenticator:id/yes"),
            "{interactive}"
        );
        let filtered = render(&n, None, Some("YES"), true, "s");
        assert!(filtered.contains("\"Yes\""), "{filtered}");
        assert!(!filtered.contains("Enter the number"), "{filtered}");
        assert!(
            render(&nodes("<hierarchy></hierarchy>"), None, None, true, "s")
                .contains("No node matched")
        );
    }

    #[test]
    fn an_element_is_found_exactly_or_never_guessed() {
        let n = nodes(PROMPT);
        assert_eq!(find(&n, &Want::Text("Yes".into())).unwrap(), 3);
        assert_eq!(find(&n, &Want::Text("yes".into())).unwrap(), 3);
        assert_eq!(find(&n, &Want::Id("yes".into())).unwrap(), 3);
        assert_eq!(
            find(&n, &Want::Id("com.azure.authenticator:id/code".into())).unwrap(),
            2
        );
        // A unique substring is enough; several are a refusal, never the first.
        assert_eq!(find(&n, &Want::Text("Enter the".into())).unwrap(), 1);
        assert!(find(&n, &Want::Text("e".into())).is_err());
        assert!(find(&n, &Want::Text("Cancel".into()))
            .unwrap_err()
            .contains("no element"));
        assert!(find(&n, &Want::Text("  ".into()))
            .unwrap_err()
            .contains("must not be empty"));
        // A doubled button is refused by its exact text too.
        let doubled = "<hierarchy><node text=\"OK\" class=\"android.widget.Button\" bounds=\"[0,0][10,10]\" /><node text=\"OK\" class=\"android.widget.Button\" bounds=\"[20,20][30,30]\" /></hierarchy>";
        let e = find(&nodes(doubled), &Want::Text("OK".into())).unwrap_err();
        assert!(e.contains("2 elements"), "{e}");
    }

    #[test]
    fn the_foreground_activity_is_read() {
        let out = "  mCurrentFocus=Window{7ffce4 u0 com.azure.authenticator/com.microsoft.identity.clientui.MainActivity}\n  mFocusedApp=AppWindowToken{abc}";
        assert_eq!(
            parse_foreground(out).as_deref(),
            Some("com.azure.authenticator/com.microsoft.identity.clientui.MainActivity")
        );
        assert_eq!(parse_foreground("nothing here"), None);
    }

    #[test]
    fn notifications_are_read_and_time_is_readable() {
        let notes = parse_notifications(DUMP, MAX_NOTES);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].package, "com.whatsapp");
        assert_eq!(notes[0].title, "Giuseppe");
        assert_eq!(notes[0].text, "Ciao, how are you?");
        assert_eq!(notes[0].subtext, "2 new messages");
        assert_eq!(notes[0].when_ms, 1_765_792_260_000);
        assert_eq!(notes[1].package, "com.google.android.apps.maps");

        let text = render_notes(&notes, "s");
        assert!(
            text.contains("com.whatsapp — Giuseppe: Ciao, how are you? (2 new messages)"),
            "{text}"
        );
        assert!(text.contains("UTC"), "{text}");
        assert!(render_notes(&[], "s").contains("no active notification"));

        // Epoch milliseconds as a UTC civil date, with no date library.
        assert_eq!(format_when(0), "unknown");
        assert_eq!(format_when(1), "1970-01-01 00:00 UTC");
        assert_eq!(format_when(86_399_999), "1970-01-01 23:59 UTC");
        assert_eq!(format_when(1_765_792_260_000), "2025-12-15 09:51 UTC");
        assert_eq!(format_when(-1), "unknown");
        assert_eq!(parse_notifications("no records at all", MAX_NOTES).len(), 0);
        assert_eq!(parse_notifications(DUMP, 1).len(), 1);
    }

    /// An action as the model sends it: one object with a `type`.
    fn action(v: serde_json::Value) -> ActionArg {
        serde_json::from_value(v).expect("an action the schema allows")
    }

    #[test]
    fn an_action_becomes_one_device_script() {
        let n = nodes(PROMPT);
        let tap = plan(&action(json!({"type": "tap_text", "text": "Yes"})), &n).unwrap();
        assert_eq!(
            tap,
            Step::Device {
                script: "input tap 300 1170".to_owned(),
                say: "tapped \"Yes\" at (300,1170)".to_owned(),
            }
        );
        let id = plan(&action(json!({"type": "tap_id", "id": "code"})), &n).unwrap();
        assert!(matches!(id, Step::Device { ref script, .. } if script == "input tap 540 960"));
        let desc = plan(
            &action(json!({"type": "tap_desc", "desc": "More options"})),
            &nodes(
                "<hierarchy><node class=\"android.widget.Button\" content-desc=\"More options\" bounds=\"[0,0][100,100]\" /></hierarchy>",
            ),
        )
        .unwrap();
        assert!(matches!(desc, Step::Device { ref script, .. } if script == "input tap 50 50"));
        let xy = plan(&action(json!({"type": "tap_xy", "x": 10, "y": 20})), &n).unwrap();
        assert!(matches!(xy, Step::Device { ref script, .. } if script == "input tap 10 20"));
        let key = plan(&action(json!({"type": "key", "key": "back"})), &n).unwrap();
        assert!(matches!(key, Step::Device { ref script, .. } if script == "input keyevent 4"));
        let swipe = plan(
            &action(
                json!({"type": "swipe", "x1": 1, "y1": 2, "x2": 3, "y2": 4, "duration_ms": 9000}),
            ),
            &n,
        )
        .unwrap();
        match swipe {
            Step::Device { script, .. } => assert_eq!(script, "input swipe 1 2 3 4 5000"),
            _ => panic!("a swipe is a device script"),
        }
        let typed = plan(
            &action(json!({"type": "type_text", "text": "a b", "target_id": "code", "clear_first": true})),
            &n,
        )
        .unwrap();
        match typed {
            Step::Device { script, say } => {
                assert_eq!(
                    script,
                    "input tap 540 960; input keyevent 123; input keycombination 113 29; input keyevent 67; input text 'a%sb'"
                );
                assert_eq!(say, "focused com.azure.authenticator:id/code and typed");
            }
            _ => panic!("a typed action is a device script"),
        }
        let bare = plan(&action(json!({"type": "type_text", "text": "42"})), &n).unwrap();
        assert!(matches!(bare, Step::Device { ref script, .. } if script == "input text '42'"));
        let wait = plan(
            &action(json!({"type": "wait_text", "text": "Yes", "timeout_ms": 99_000})),
            &n,
        )
        .unwrap();
        match wait {
            Step::Wait { timeout, .. } => {
                assert_eq!(timeout, Duration::from_millis(MAX_WAIT_MS));
            }
            _ => panic!("a wait_text is a wait"),
        }
        assert_eq!(
            plan(
                &action(json!({"type": "launch_app", "package": "com.whatsapp"})),
                &n
            )
            .unwrap(),
            Step::App(AppOp::Launch("com.whatsapp".to_owned()))
        );
        assert_eq!(
            plan(
                &action(json!({"type": "stop_app", "package": "com.whatsapp"})),
                &n
            )
            .unwrap(),
            Step::App(AppOp::Stop("com.whatsapp".to_owned()))
        );
        assert_eq!(
            plan(&action(json!({"type": "list_apps", "filter": "what"})), &n).unwrap(),
            Step::App(AppOp::List(Some("what".to_owned())))
        );
        // A lookup that matches nothing is refused before anything is touched.
        let e = plan(&action(json!({"type": "tap_text", "text": "Cancel"})), &n).unwrap_err();
        assert!(e.contains("no element"), "{e}");
        // A field its type needs is asked for, never guessed.
        let e = plan(&action(json!({"type": "tap_text"})), &n).unwrap_err();
        assert!(e.contains("`text` is required"), "{e}");
        let e = plan(&action(json!({"type": "tap_xy", "x": 1})), &n).unwrap_err();
        assert!(e.contains("`y` is required"), "{e}");
        // And the wire format is the one the schema shows: nothing else is an action.
        for v in [
            json!({"type": "tap_everything"}),
            json!({"type": "tap_text", "text": "Yes", "colour": "red"}),
            json!({"text": "Yes"}),
        ] {
            assert!(
                serde_json::from_value::<ActionArg>(v.clone()).is_err(),
                "{v}"
            );
        }
    }

    #[test]
    fn keys_and_packages_are_checked() {
        assert_eq!(key_code("BACK").unwrap(), 4);
        assert_eq!(key_code("keycode_enter").unwrap(), 66);
        assert_eq!(key_code("KEYCODE_DEL").unwrap(), 67);
        assert_eq!(key_code("187").unwrap(), 187);
        assert!(key_code("").is_err());
        assert!(key_code("999").is_err());
        assert!(key_code("rm -rf /").is_err());

        for v in [
            json!({"type": "tap_text", "text": ""}),
            json!({"type": "tap_text", "text": "a\u{7}b"}),
            json!({"type": "tap_id", "id": "x".repeat(201)}),
            json!({"type": "tap_xy", "x": 5000, "y": 1}),
            json!({"type": "tap_xy", "x": 1}),
            json!({"type": "type_text", "text": "x".repeat(501)}),
            json!({"type": "key", "key": "nope"}),
            json!({"type": "key"}),
            json!({"type": "swipe", "x1": 0, "y1": 0, "x2": 9000, "y2": 0}),
            json!({"type": "wait_text", "text": "Yes", "timeout_ms": 16_000}),
            json!({"type": "launch_app", "package": "com;rm"}),
            json!({"type": "stop_app", "package": ""}),
            json!({"type": "stop_app"}),
            json!({"type": "list_apps", "filter": "f".repeat(65)}),
        ] {
            let a = action(v);
            assert!(check_action(&a).is_err(), "{a:?} was accepted");
        }
        for v in [
            json!({"type": "tap_xy", "x": 0, "y": 4096}),
            json!({"type": "key", "key": "HOME"}),
            json!({"type": "list_apps"}),
            json!({"type": "tap_desc", "desc": "More"}),
            json!({"type": "type_text", "text": "42", "clear_first": true}),
        ] {
            let a = action(v);
            assert!(check_action(&a).is_ok(), "{a:?} was refused");
        }
    }

    #[test]
    fn apps_are_listed_and_filtered() {
        let out = "Activities by filter:\ncom.whatsapp/.MainActivity\ncom.azure.authenticator/.Main\ncom.whatsapp/.Main\nnot a package\n";
        assert_eq!(
            app_list(out, None),
            vec!["com.azure.authenticator", "com.whatsapp"]
        );
        assert_eq!(app_list(out, Some("WHAT")), vec!["com.whatsapp"]);
        assert!(app_list(out, Some("nope")).is_empty());
    }

    #[test]
    fn codes_are_two_digits_and_never_longer() {
        assert_eq!(two_digits("42"), Some("42"));
        assert_eq!(two_digits(" 42 "), Some("42"));
        assert_eq!(
            two_digits("7"),
            None,
            "one digit is not a number-matching code"
        );
        assert_eq!(two_digits("4242"), None);
        assert_eq!(two_digits("ab"), None);
        assert_eq!(two_digits(""), None);
        assert_eq!(two_digits("１２"), None);

        let n = nodes(CODES);
        let codes = totp_codes(&n);
        assert_eq!(
            codes,
            vec![
                ("123456".to_owned(), "nez@example.com".to_owned()),
                ("654789".to_owned(), "Lucina @work".to_owned()),
            ]
        );
        assert_eq!(totp("12:34"), None, "a clock is not a code");
        assert_eq!(totp("1234567"), None);
        assert!(totp_codes(&nodes(PROMPT)).is_empty());
    }

    #[test]
    fn the_prompt_and_its_yes_button_are_found() {
        let n = nodes(PROMPT);
        assert_eq!(
            prompt(&n).map(|f| f.resource_id.as_str()),
            Some("com.azure.authenticator:id/code")
        );
        assert_eq!(yes_button(&n).map(|y| y.text.as_str()), Some("Yes"));
        // A screen with no prompt has neither.
        let bare = nodes(CODES);
        assert!(prompt(&bare).is_none());
        assert_eq!(yes_button(&bare), None);
        // A screen that only asks for the number still has its field.
        let asking = "<hierarchy><node text=\"Enter the number\" class=\"android.widget.TextView\" bounds=\"[0,0][10,10]\" /><node text=\"\" class=\"android.widget.EditText\" resource-id=\"c\" bounds=\"[0,20][10,40]\" /></hierarchy>";
        let an = nodes(asking);
        assert_eq!(prompt(&an).map(|f| f.resource_id.as_str()), Some("c"));
        assert_eq!(yes_button(&an), None);
    }

    #[test]
    fn the_dump_command_names_one_serial_and_cleans_up() {
        let c = dump_command("192.168.240.112:5555");
        assert_eq!(c.matches("-s 192.168.240.112:5555").count(), 5);
        assert!(c.contains(M_DUMP) && c.contains(M_FOCUS), "{c}");
        assert!(c.contains(M_DUMP_FAIL), "{c}");
        assert!(!c.contains("pkill"), "pkill must not be used: {c}");
        assert!(c.contains("uiautomator dump /sdcard/lucina-phone.xml"));
        assert!(c.contains("rm -f /sdcard/lucina-phone.xml"));
        assert!(c.contains("exec-out cat /sdcard/lucina-phone.xml"));
        assert!(c.contains("mCurrentFocus"));
        // The guard asks the phone what it is before anything is done to it.
        let g = guard_command(Some("192.168.240.112:5555"));
        assert!(g.contains("adb devices -l"), "{g}");
        assert!(g.contains("getprop ro.product.model"));
        assert!(g.contains(M_PROPS));
        assert!(!guard_command(None).contains(M_PROPS));
    }

    #[test]
    fn unverified_or_unsafe_devices_are_refused() {
        // Configured serial with empty adb model and empty getprop fails closed (F2).
        let blank = format!(
            "List of devices attached\n{DEFAULT_SERIAL} device transport_id:1\n{M_PROPS}\n\n\n"
        );
        assert_eq!(
            resolve(Some(DEFAULT_SERIAL), &blank),
            Err(TargetError::NotPhone("unknown".to_owned()))
        );
        // Discovery branch skips unsafe serials even if their model matches (F1).
        let unsafe_dev = "List of devices attached\n\
            bad;serial device product:waydroid_x86_64 model:Nothing_CMF_Phone_1\n";
        assert_eq!(resolve(None, unsafe_dev), Err(TargetError::NoDevices));
    }

    #[test]
    fn historical_notifications_are_excluded_and_when_falls_back() {
        let dump = "Current Notification Manager state:\n \
          mArchive=Archive (0 notifications)\n \
          Snoozed notifications:\n \
          Notification List:\n \
          NotificationRecord: key=0|com.whatsapp|1|100|null|10033\n \
            pkg=com.whatsapp user=UserHandle{0} id=1 tag=null\n \
            android.title=String (Active)\n \
            android.text=String (Hello)\n \
            postTime=2025-12-15T09:51:00Z\n \
            when=1765792260000\n \
          Historical Notifications:\n \
          NotificationRecord: key=0|com.whatsapp|2|100|null|10033\n \
            pkg=com.whatsapp user=UserHandle{0} id=2 tag=null\n \
            android.title=String (Dismissed)\n \
            android.text=String (Old)\n \
            postTime=1765792000000\n";
        let notes = parse_notifications(dump, MAX_NOTES);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(notes[0].title, "Active");
        assert_eq!(notes[0].when_ms, 1_765_792_260_000);
    }

    #[test]
    fn pull_refresh_swipe_stays_inside_screen_bounds() {
        let n = nodes(PROMPT);
        let (x1, y1, x2, y2) = pull_refresh_swipe(&n);
        assert_eq!(x1, x2);
        assert!(x1 > 0 && x1 < 1080, "x={x1}");
        assert!(y1 > 0 && y1 < y2 && y2 < 1920, "y1={y1}, y2={y2}");
        // Fallback when nodes are empty stays strictly inside a 540x1200 phone screen.
        assert_eq!(pull_refresh_swipe(&[]), (270, 300, 270, 720));
    }

    #[test]
    fn foreground_check_matches_exact_package() {
        assert!(check_foreground(
            "s",
            Some("com.azure.authenticator/com.microsoft.Main"),
            MS_AUTHENTICATOR
        )
        .is_ok());
        assert!(check_foreground("s", Some("com.whatsapp/.Home"), MS_AUTHENTICATOR).is_err());
        assert!(check_foreground(
            "s",
            Some("com.azure.authenticator.evil/.Main"),
            MS_AUTHENTICATOR
        )
        .is_err());
        assert!(check_foreground("s", None, MS_AUTHENTICATOR).is_err());
    }
}
