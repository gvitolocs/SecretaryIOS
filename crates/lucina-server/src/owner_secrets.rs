//! "Add secret": the owner stores secrets (and creates projects) in Infisical
//! from the apps, and Lucina keeps every value away from her sinks.
//!
//! - `POST /api/secretary/secrets/grant {grant, value? | held?}`: relays an
//!   owner grant (signed by secretary-server after the owner confirmed on a
//!   device) to infisical-brokerd as op `grant`. Lucina cannot make a grant;
//!   she only passes it on with the value. After a save she writes a receipt
//!   (names and fingerprint, never the value) to the timeline and learns the
//!   value in the redactor under its name. Every relayed grant leaves one
//!   line in [`grants_file`] (what it named and how it went, never the value,
//!   the grant itself or a token): his own acts, evidence for decisions.
//! - **`/secret NAME VALUE [target]`** in any chat is answered here, before
//!   the model, the timeline, Honcho, recent turns and the replay cache: the
//!   value is held in memory ([`HeldSecrets`], 10 minutes, zeroized) and
//!   Lucina posts a card that opens the app's sheet with it.
//! - **Token shapes in a normal message** (the redactor's detector) are
//!   masked in the turn text before anything runs; each one is held the
//!   same way and Lucina offers "Save as secret?".
//! - **"crea un progetto Infisical per X"** gets a card that opens the
//!   sheet's new-project step; nothing is created without the owner's tap.
//! - `POST /api/secretary/secrets/request {name, project, environment, path?,
//!   reason, from?, new_project?, plan?, run?, env?}`: an agent
//!   (secretary-mcp `secret_request`) asks the owner for a secret **by name**
//!   and sends a plan (the steps, and the tool to run). Lucina posts a card
//!   that opens the sheet prefilled; he pastes the value and saves it the
//!   usual way (a grant). A request that carries a value, or a plan that
//!   looks like one, is refused.
//! - `POST /api/secretary/secrets/run`: the agent names a secret that is
//!   already stored, the plan, and a program. Lucina finds the value on this
//!   Lucina secrets and starts the program with it in one environment variable.
//!   The value never passes through the agent. The run is not written to the
//!   owner's chat: that line was a phone notification for every command.
//!   Requests wait in [`crate::secret_requests`]: one card at a time.
//! - **"salva un segreto [NAME] [progetto/ambiente]"** ([`secret_words`]) puts the owner's own
//!   request in that queue, before the model. A message shaped like `NAME value` is not recorded.

use std::collections::HashMap;
use std::future::Future;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use lucina_secrets::SecretValue;
use lucina_store::timeline::{Meta, NewItem, TimelineStore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use zeroize::Zeroize;

use crate::api::ApiError;

/// Default broker socket.
pub const DEFAULT_SOCKET: &str = "/run/infisical-broker/broker.sock";
/// How long a held value waits for the owner.
pub const HOLD_TTL: Duration = Duration::from_secs(600);
/// Held values at most (the oldest go first).
pub const HOLD_MAX: usize = 20;
/// Largest broker answer.
const MAX_LINE: u64 = 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct BrokerConfig {
    /// `LUCINA_BROKER_SOCKET`.
    pub socket: PathBuf,
    /// `LUCINA_BROKER_GRANTS_TOKEN_FILE`: the relay caller's token (a caller
    /// with no grants of its own; unset: "Add secret" answers 503).
    pub token_file: Option<PathBuf>,
}

impl BrokerConfig {
    pub fn from_lookup(get: &impl Fn(&str) -> Option<String>) -> Self {
        Self {
            socket: get("LUCINA_BROKER_SOCKET")
                .map(|p| PathBuf::from(p.trim()))
                .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET)),
            token_file: get("LUCINA_BROKER_GRANTS_TOKEN_FILE")
                .map(|p| PathBuf::from(p.trim()))
                .filter(|p| !p.as_os_str().is_empty()),
        }
    }

    /// The relay token, registered with the redactor (never a sink).
    fn token(&self) -> Result<SecretValue, ApiError> {
        let file = self.token_file.as_ref().ok_or_else(|| {
            ApiError::new(
                503,
                "secrets_unconfigured",
                "LUCINA_BROKER_GRANTS_TOKEN_FILE is not set",
            )
        })?;
        let mut raw = std::fs::read_to_string(file).map_err(|e| {
            tracing::warn!(error = %e.kind(), "broker grants token unreadable");
            ApiError::new(
                503,
                "secrets_unconfigured",
                "the broker token is unreadable",
            )
        })?;
        let token = raw.trim().to_owned();
        raw.zeroize();
        lucina_secrets::redactor().register("LUCINA_BROKER_GRANTS_TOKEN", &token);
        Ok(SecretValue::new(token))
    }
}

struct Held {
    at: Instant,
    value: SecretValue,
}

/// Values the owner typed or pasted into chat, waiting for "Save as
/// secret". Memory only; zeroized when taken, expired or evicted.
#[derive(Default)]
pub struct HeldSecrets {
    map: Mutex<HashMap<String, Held>>,
}

impl std::fmt::Debug for HeldSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldSecrets").finish_non_exhaustive()
    }
}

fn random_id() -> String {
    let mut b = [0u8; 12];
    getrandom::fill(&mut b).expect("OS random");
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("held-{hex}")
}

impl HeldSecrets {
    /// Hold `value`; returns its id.
    pub fn hold(&self, value: &str) -> String {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, h| h.at.elapsed() < HOLD_TTL);
        while map.len() >= HOLD_MAX {
            let oldest = map.iter().min_by_key(|(_, h)| h.at).map(|(k, _)| k.clone());
            match oldest {
                Some(k) => map.remove(&k),
                None => break,
            };
        }
        let id = random_id();
        map.insert(
            id.clone(),
            Held {
                at: Instant::now(),
                value: SecretValue::new(value.to_owned()),
            },
        );
        id
    }

    /// The value (a copy) while it is held.
    pub fn get(&self, id: &str) -> Option<SecretValue> {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, h| h.at.elapsed() < HOLD_TTL);
        map.get(id).map(|h| h.value.duplicate())
    }

    /// Forget it (after a save).
    pub fn drop_id(&self, id: &str) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    pub fn len(&self) -> usize {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Zero every string in a JSON value (before dropping a value-bearing one).
pub(crate) fn wipe_value(v: &mut Value) {
    wipe(v);
}

fn wipe(v: &mut Value) {
    match v {
        Value::String(s) => s.zeroize(),
        Value::Array(a) => a.iter_mut().for_each(wipe),
        Value::Object(o) => o.values_mut().for_each(wipe),
        _ => {}
    }
}

/// One request to the broker; `Err((code, message))` for its refusals.
pub(crate) async fn broker_call(
    socket: &std::path::Path,
    mut req: Value,
) -> Result<Value, (String, String)> {
    let fut = async {
        let stream = tokio::net::UnixStream::connect(socket).await.map_err(|e| {
            (
                "broker_unavailable".to_owned(),
                format!("connect: {}", e.kind()),
            )
        })?;
        let (rd, mut wr) = stream.into_split();
        let mut line = serde_json::to_vec(&req).unwrap_or_default();
        line.push(b'\n');
        let w = wr.write_all(&line).await;
        line.zeroize();
        w.map_err(|e| {
            (
                "broker_unavailable".to_owned(),
                format!("write: {}", e.kind()),
            )
        })?;
        let _ = wr.flush().await;
        let mut buf = Vec::new();
        BufReader::new(rd)
            .take(MAX_LINE)
            .read_until(b'\n', &mut buf)
            .await
            .map_err(|e| {
                (
                    "broker_unavailable".to_owned(),
                    format!("read: {}", e.kind()),
                )
            })?;
        let v: Value = serde_json::from_slice(&buf).map_err(|_| {
            (
                "broker_unavailable".to_owned(),
                "malformed broker answer".to_owned(),
            )
        })?;
        buf.zeroize();
        if v["ok"] == Value::Bool(true) {
            return Ok(v["result"].clone());
        }
        Err((
            v["error"]["code"]
                .as_str()
                .unwrap_or("broker_error")
                .to_owned(),
            v["error"]["message"].as_str().unwrap_or("").to_owned(),
        ))
    };
    let out = tokio::time::timeout(Duration::from_secs(60), fut)
        .await
        .unwrap_or_else(|_| {
            Err((
                "broker_unavailable".into(),
                "the broker did not answer".into(),
            ))
        });
    wipe(&mut req);
    out
}

fn broker_error(code: &str, message: &str) -> ApiError {
    let status = match code {
        c if c.starts_with("grant_") => 403,
        "not_allowed" | "unauthorized" => 403,
        "exists" => 409,
        "unknown_project" | "unknown_environment" | "not_found" => 404,
        "bad_request" | "bad_ref" => 400,
        "broker_unavailable" | "upstream_unavailable" => 503,
        "upstream_unauthorized" => 502,
        _ => 502,
    };
    let message = if code == "upstream_unauthorized" {
        format!("Infisical refused the owner identity ({message}). Creating projects needs an organization role that allows it.")
    } else {
        message.to_owned()
    };
    let mut message = message;
    lucina_secrets::redactor().redact_string(&mut message);
    ApiError::new(status, code, message)
}

/// The receipt Lucina writes after a save: names and fingerprint only.
pub fn receipt_text(r: &Value) -> String {
    let project = r["project"]["name"].as_str().unwrap_or("?");
    let verb = if r["action"] == "updated" {
        "Updated"
    } else {
        "Saved"
    };
    format!(
        "{verb} `{}` in {project} / {} / {} (fingerprint {})",
        r["key"].as_str().unwrap_or("?"),
        r["environment"].as_str().unwrap_or("?"),
        r["path"].as_str().unwrap_or("/"),
        r["fingerprint"].as_str().unwrap_or("?"),
    )
}

/// Write a Lucina item; its id (for the chat response, so clients dedupe it).
pub(crate) fn lucina_item(
    timeline: &TimelineStore,
    text: &str,
    kind: &str,
    meta: Option<Meta>,
) -> Option<String> {
    let mut m = Meta::kind(kind);
    if let Some(extra) = meta {
        m = m.merge(extra);
    }
    timeline
        .record(NewItem {
            channel: "web".into(),
            role: "lucina".into(),
            text: text.to_owned(),
            meta: Some(m),
            ..NewItem::default()
        })
        .map(|i| i.id)
}

pub(crate) fn rich_meta(bubbles: Vec<String>, actions: Vec<Value>) -> Option<Meta> {
    let raw = json!({"format": "v1", "bubbles": bubbles, "blocks": [], "actions": actions});
    lucina_store::rich::normalize(&raw)
        .ok()
        .map(|(m, _)| Meta::rich(&m))
}

/// `LUCINA_SECRET_GRANTS_FILE`, default `<data_dir>/secret-grants.jsonl`: one line per relayed grant.
pub fn grants_file(data_dir: &Path) -> PathBuf {
    std::env::var("LUCINA_SECRET_GRANTS_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| data_dir.join("secret-grants.jsonl"))
}

/// What a grant names, for [`grants_file`]: the action and its names only (project, environment,
/// path, key, the caller it is for). Never the value, its hash, a held id, the signature or a token.
fn grant_record(grant: &str) -> Value {
    let payload = grant
        .split('.')
        .nth(1)
        .and_then(|p| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(p)
                .ok()
        })
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap_or(Value::Null);
    let text = |key: &str| {
        payload[key]
            .as_str()
            .map(|s| s.chars().take(256).collect::<String>())
    };
    let mut out = json!({"ts": lucina_store::timeutil::now_iso(), "op": text("act").unwrap_or_else(|| "unknown".into())});
    for key in [
        "project",
        "environment",
        "path",
        "key",
        "project_name",
        "slug",
    ] {
        if let Some(v) = text(key) {
            out[key] = json!(v);
        }
    }
    if let Some(caller) = ["caller", "service", "grantee"]
        .iter()
        .find_map(|k| text(k))
    {
        out["caller"] = json!(caller);
    }
    out
}

/// Append one line to [`grants_file`] (mode 0600); a failure is logged, never the caller's problem.
fn record_grant(path: &Path, line: &Value) {
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        let mut bytes = serde_json::to_vec(line)?;
        bytes.push(b'\n');
        f.write_all(&bytes)
    };
    if let Err(e) = write() {
        tracing::warn!(path = %path.display(), error = %e.kind(), "secret grant record not written");
    }
}

/// `POST /api/secretary/secrets/grant`.
pub async fn relay(st: &crate::AppState, mut body: Value) -> Result<Value, ApiError> {
    let grant = body["grant"]
        .as_str()
        .filter(|g| g.starts_with("g1.") && g.len() <= 4096)
        .ok_or_else(|| ApiError::bad_request("grant is required"))?
        .to_owned();
    let held = body["held"].as_str().map(str::to_owned);
    let request_id = body["request"]
        .as_str()
        .filter(|r| r.len() <= 64)
        .map(str::to_owned);
    let value: Option<SecretValue> = match (body.get("value"), &held) {
        (Some(Value::String(v)), None) => Some(SecretValue::new(v.clone())),
        (None, Some(id)) => Some(st.held_secrets.get(id).ok_or_else(|| {
            ApiError::new(
                410,
                "held_expired",
                "Lucina no longer holds that value (10 minutes); paste it into the sheet",
            )
        })?),
        (None, None) => None,
        _ => return Err(ApiError::bad_request("give value or held, not both")),
    };
    wipe(&mut body);
    let token = st.cfg.broker.token()?;
    let mut record = grant_record(&grant);
    let mut req = json!({"token": token.expose_secret(), "op": "grant", "grant": grant});
    if let Some(v) = &value {
        req["value"] = json!(v.expose_secret());
    }
    let answer = broker_call(&st.cfg.broker.socket, req).await;
    match &answer {
        Ok(_) => record["outcome"] = json!("ok"),
        Err((code, _)) => {
            record["outcome"] = json!("error");
            record["error"] = json!(code);
        }
    }
    record_grant(&grants_file(&st.cfg.data_dir), &record);
    let result = answer.map_err(|(c, m)| broker_error(&c, &m))?;
    if let Some(list) = result.get("projects").and_then(Value::as_array) {
        remember_projects(list, true);
    }
    if result.get("fingerprint").is_some() {
        // A save: learn the value under its name, forget the held copy, write the receipt.
        let name = result["key"].as_str().unwrap_or("SECRET").to_owned();
        if let Some(v) = &value {
            if let Err(why) = lucina_secrets::redactor().try_register(&name, v.expose_secret()) {
                tracing::warn!(name = %name, error = %why, "saved secret not registered with the redactor");
            }
        }
        if let Some(id) = &held {
            st.held_secrets.drop_id(id);
        }
        let text = receipt_text(&result);
        let _ = lucina_item(&st.timeline, &format!("✅ {text}"), "secret_receipt", None);
        tracing::info!(name = %name, action = result["action"].as_str().unwrap_or(""), "owner secret saved");
        // After the receipt: the next request's card comes below it.
        // What the secret is for: the card's reason, kept beside Lucina's audit log so her secrets
        // status says it (lucina_secrets::purpose). Names and words only.
        if let (Some(reason), Some(path)) = (
            st.secret_requests.open_reason(request_id.as_deref(), &name),
            st.secrets.as_ref().and_then(|s| s.config().purposes_path()),
        ) {
            let project = result["project"]["name"]
                .as_str()
                .or(result["project"]["slug"].as_str())
                .unwrap_or("?");
            let place = format!(
                "{project} / {} / {}",
                result["environment"].as_str().unwrap_or("?"),
                result["path"].as_str().unwrap_or("/")
            );
            match lucina_secrets::purpose::record(
                &path,
                &name,
                &reason,
                &place,
                &lucina_store::timeutil::now_iso(),
            ) {
                Ok(true) => tracing::info!(name = %name, "secret purpose recorded"),
                Ok(false) => {
                    tracing::info!(name = %name, "secret purpose not kept: empty or looked like a value")
                }
                Err(e) => tracing::warn!(name = %name, error = %e, "secret purpose not recorded"),
            }
        }
        let next = st.secret_requests.saved(request_id.as_deref(), &result);
        let mut out = result;
        out["receipt"] = json!(text);
        out["nextItemId"] = json!(next);
        return Ok(out);
    }
    if let Some(p) = result
        .get("project")
        .filter(|_| result.get("access").is_some())
    {
        remember_projects(std::slice::from_ref(p), false);
        let envs: Vec<&str> = p["environments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e["slug"].as_str())
            .collect();
        let text = format!(
            "✅ Created Infisical project {} ({}). Agents and services have no access to it; tell me if one should.",
            p["name"].as_str().unwrap_or("?"),
            envs.join(", ")
        );
        let _ = lucina_item(&st.timeline, &text, "secret_project", None);
        let mut out = result.clone();
        out["receipt"] = json!(text);
        return Ok(out);
    }
    Ok(result)
}

// ---------------------------------------------------------------- chat guard

/// A parsed `/secret NAME VALUE [target]` (the value stays here).
pub struct SecretCommand {
    pub name: Option<String>,
    pub value: Option<SecretValue>,
    pub target: Option<String>,
}

/// `/secret` (any case) followed by whitespace or the end.
pub fn is_secret_command(text: &str) -> bool {
    let t = text.trim_start();
    let Some(head) = t.get(..7) else {
        return false;
    };
    head.eq_ignore_ascii_case("/secret") && t[7..].chars().next().is_none_or(char::is_whitespace)
}

pub fn parse_secret_command(text: &str) -> SecretCommand {
    let rest = text.trim_start().get(7..).unwrap_or("");
    let mut parts = rest.split_whitespace();
    let name = parts.next().map(str::to_owned);
    let value = parts.next().map(|v| SecretValue::new(v.to_owned()));
    let target = parts.next().map(str::to_owned);
    SecretCommand {
        name,
        value,
        target,
    }
}

/// The language of Lucina's secret cards: English, or Danish for a Danish message (never Italian: owner rule 2026-11-02).
pub fn lang_of(text: &str) -> &'static str {
    crate::rich::guess_language(text, text)
}

/// Lucina's fixed texts for the secret cards, per language.
struct Texts {
    save: &'static str,
    add: &'static str,
    no: &'static str,
    save_n: &'static str,
    create: &'static str,
    not_now: &'static str,
    it_word: &'static str,
    held: &'static str,
    usage: &'static str,
    offer: &'static str,
    chars: &'static str,
    project: &'static str,
    chat_app: &'static str,
    words_named: &'static str,
    words_noplace: &'static str,
    words_blank: &'static str,
    words_value: &'static str,
    words_more: &'static str,
    words_waiting: &'static str,
    words_full: &'static str,
}

fn texts(lang: &str) -> Texts {
    match lang {
        "en" => Texts {
            save: "Save as secret",
            add: "Add secret",
            no: "No",
            save_n: "Save secret {n}",
            create: "Create project",
            not_now: "Not now",
            it_word: "it",
            held: "🔐 I didn't read or store that. Tap \"Save as secret\" to pick where `{name}` goes (I keep the value for 10 minutes, in memory only).",
            usage: "🔐 Use /secret NAME VALUE [project/env/path or alias], or open \"Add secret\" in the app.",
            offer: "🔐 Your message had something that looks like a secret ({what}). I hid it from my memory and from the model. Save it as a secret?",
            chars: "characters",
            project: "Create the Infisical project \"{name}\"? Tap to confirm in the app. It gets no access for agents or services until you say so.",
            chat_app: " The card is in the Secretary app. This chat app keeps your message: delete it there.",
            words_named: "🔐 The card for `{name}` in {place} is ready: paste the value there. It goes straight to Infisical, never to this chat or my memory.",
            words_noplace: "🔐 The card for `{name}` is ready: pick the place and paste the value there. It goes straight to Infisical, never to this chat or my memory.",
            words_blank: "🔐 The card is ready: name, place and value go there. The value goes straight to Infisical, never to this chat or my memory.",
            words_value: "🔐 I didn't read or store what you wrote after the name: paste the value in the card.",
            words_more: "{n} more follow, one at a time.",
            words_waiting: "🔐 Finish the card you have open: this one follows it.",
            words_full: "🔐 There are too many secret requests open: answer some of those first.",
        },
        "da" => Texts {
            save: "Gem som hemmelighed",
            add: "Tilføj hemmelighed",
            no: "Nej",
            save_n: "Gem hemmelighed {n}",
            create: "Opret projekt",
            not_now: "Ikke nu",
            it_word: "den",
            held: "🔐 Jeg har hverken læst eller gemt det. Tryk \"Gem som hemmelighed\" for at vælge, hvor `{name}` skal hen (jeg holder værdien i 10 minutter, kun i hukommelsen).",
            usage: "🔐 Brug /secret NAVN VÆRDI [projekt/miljø/sti eller alias], eller åbn \"Tilføj hemmelighed\" i appen.",
            offer: "🔐 Din besked indeholdt noget, der ligner en hemmelighed ({what}). Jeg har skjult det for min hukommelse og for modellen. Skal jeg gemme det som hemmelighed?",
            chars: "tegn",
            project: "Skal jeg oprette Infisical-projektet \"{name}\"? Bekræft i appen. Agenter og tjenester får ingen adgang, før du siger til.",
            chat_app: " Kortet ligger i Secretary-appen. Denne chat-app gemmer din besked: slet den der.",
            words_named: "🔐 Kortet til `{name}` i {place} er klar: indsæt værdien der. Den går direkte til Infisical, aldrig til denne chat eller min hukommelse.",
            words_noplace: "🔐 Kortet til `{name}` er klar: vælg stedet og indsæt værdien der. Den går direkte til Infisical, aldrig til denne chat eller min hukommelse.",
            words_blank: "🔐 Kortet er klar: navn, sted og værdi skrives der. Værdien går direkte til Infisical, aldrig til denne chat eller min hukommelse.",
            words_value: "🔐 Jeg har hverken læst eller gemt det, du skrev efter navnet: indsæt værdien i kortet.",
            words_more: "{n} mere følger, én ad gangen.",
            words_waiting: "🔐 Gør det åbne kort færdigt først: dette følger bagefter.",
            words_full: "🔐 Der er for mange åbne anmodninger om hemmeligheder: svar på nogle af dem først.",
        },
        // Never Italian (owner rule 2026-11-02): anything else is English.
        _ => texts("en"),
    }
}

/// The note added to a `/secret` answer sent to a chat app (Telegram, Discord).
pub fn chat_app_note(lang: &str) -> &'static str {
    texts(lang).chat_app
}

fn save_action(label: &str, held: &str, name: Option<&str>, target: Option<&str>) -> Value {
    let mut payload = json!({"mode": "save", "held": held});
    if let Some(n) = name {
        payload["name"] = json!(n);
    }
    if let Some(t) = target {
        payload["target"] = json!(t);
    }
    json!({"id": "save-secret", "label": label, "emoji": "🔐", "kind": "secret", "payload": payload})
}

/// The answer to a `/secret` message (before any sink): the reply and the
/// id of Lucina's card. `timeline`: where the card goes (the owner's
/// timeline, so the app shows it).
pub fn answer_secret_command(
    st: &crate::AppState,
    text: &str,
    timeline: &TimelineStore,
) -> (String, Option<String>) {
    let cmd = parse_secret_command(text);
    let tx = texts(lang_of(text.trim_start().get(7..).unwrap_or("")));
    let name_ok = cmd.name.as_deref().is_some_and(|n| {
        n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-'))
    });
    let out = match &cmd.value {
        Some(v) => {
            let held = st.held_secrets.hold(v.expose_secret());
            let name = cmd.name.as_deref().filter(|_| name_ok);
            let reply = tx.held.replace("{name}", name.unwrap_or(tx.it_word));
            let meta = rich_meta(
                vec![reply.clone()],
                vec![save_action(tx.save, &held, name, cmd.target.as_deref())],
            );
            let id = lucina_item(timeline, &reply, "secret_offer", meta);
            (reply, id)
        }
        None => {
            let reply = tx.usage.to_owned();
            let meta = rich_meta(
                vec![reply.clone()],
                vec![
                    json!({"id": "add-secret", "label": tx.add, "emoji": "🔐", "kind": "secret", "payload": {"mode": "save"}}),
                ],
            );
            let id = lucina_item(timeline, &reply, "secret_offer", meta);
            (reply, id)
        }
    };
    tracing::info!(
        has_value = cmd.value.is_some(),
        "secret command answered before the planner"
    );
    out
}

/// Mask secrets in a normal message: token shapes always, and with `words` (the owner's own turns)
/// values said in words ("the password is …"). Returns the masked text and, when something was
/// masked, the held ids with a short hint (`sk-…`, 51 chars; a value in words shows no characters).
pub fn mask_message(
    st: &crate::AppState,
    text: &str,
    words: bool,
) -> (String, Vec<(String, String)>) {
    let mut held = Vec::new();
    if words {
        for f in lucina_secrets::labelled::detect(text).iter().take(3) {
            let v = &text[f.start..f.end];
            held.push((st.held_secrets.hold(v), format!("…, {}", v.chars().count())));
        }
    }
    let masked = if words {
        lucina_secrets::labelled::mask(text)
    } else {
        std::borrow::Cow::Borrowed(text)
    };
    for d in lucina_secrets::redact::detect(&masked)
        .iter()
        .take(3usize.saturating_sub(held.len()))
    {
        let v = &masked[d.start..d.end];
        let prefix: String = v.chars().take(3).collect();
        let hint = format!("{prefix}…, {}", v.chars().count());
        held.push((st.held_secrets.hold(v), hint));
    }
    (
        lucina_secrets::redactor().redact(&masked).into_owned(),
        held,
    )
}

/// After a turn whose message had tokens: Lucina's "Save as secret?" card.
pub fn offer_held(timeline: &TimelineStore, held: &[(String, String)], lang: &str) {
    if held.is_empty() {
        return;
    }
    let tx = texts(lang);
    let what = held
        .iter()
        .map(|(_, h)| format!("{h} {}", tx.chars))
        .collect::<Vec<_>>()
        .join("; ");
    let reply = tx.offer.replace("{what}", &what);
    let mut actions: Vec<Value> = held
        .iter()
        .take(3)
        .enumerate()
        .map(|(i, (id, _))| {
            let mut a = save_action(tx.save, id, None, None);
            a["id"] = json!(format!("save-secret-{}", i + 1));
            if held.len() > 1 {
                a["label"] = json!(tx.save_n.replace("{n}", &(i + 1).to_string()));
            }
            a
        })
        .collect();
    actions.push(json!({"id": "dismiss-secret", "label": tx.no, "kind": "dismiss", "payload": {}}));
    let _ = lucina_item(
        timeline,
        &reply,
        "secret_offer",
        rich_meta(vec![reply.clone()], actions),
    );
}

/// "crea un progetto Infisical per X" / "create an Infisical project called X":
/// the project name, when the message asks for that.
pub fn project_request(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    if !lower.contains("infisical") {
        return None;
    }
    let asks = ["crea", "create", "make", "new", "nuovo", "opret", "lav"]
        .iter()
        .any(|w| lower.split(|c: char| !c.is_alphanumeric()).any(|t| t == *w));
    let project_word = ["progetto", "project", "projekt"]
        .iter()
        .any(|w| lower.contains(w));
    if !asks || !project_word {
        return None;
    }
    // The name: after "per", "for", "called", "chiamato", "named", "til", "kaldet".
    let words: Vec<&str> = text.split_whitespace().collect();
    let markers = [
        "per", "for", "called", "chiamato", "named", "nominato", "til", "kaldet",
    ];
    let i = words.iter().rposition(|w| {
        markers.contains(
            &w.to_lowercase()
                .trim_matches(|c: char| !c.is_alphanumeric()),
        )
    })?;
    let name = words[i + 1..]
        .join(" ")
        .trim_matches(|c: char| {
            c == '"'
                || c == '\''
                || c == '`'
                || c == '.'
                || c == '?'
                || c == '!'
                || c == '«'
                || c == '»'
        })
        .trim()
        .to_owned();
    let n = name.chars().count();
    ((1..=64).contains(&n) && !name.chars().any(char::is_control)).then_some(name)
}

/// The card for [`project_request`]: the reply and the card's item id.
pub fn answer_project_request(
    timeline: &TimelineStore,
    name: &str,
    lang: &str,
) -> (String, Option<String>) {
    let tx = texts(lang);
    let reply = tx.project.replace("{name}", name);
    let meta = rich_meta(
        vec![reply.clone()],
        vec![
            json!({"id": "create-project", "label": tx.create, "emoji": "🗂️", "kind": "secret",
                   "payload": {"mode": "project", "projectName": name}}),
            json!({"id": "dismiss-project", "label": tx.not_now, "kind": "dismiss", "payload": {}}),
        ],
    );
    let id = lucina_item(timeline, &reply, "secret_offer", meta);
    (reply, id)
}

// ---------------------------------------------------------------- agent requests

/// Project keys (lowercase id, name, slug, alias) from the last catalog the
/// owner's sheet loaded through Lucina: names only, memory only. `None`
/// until one passes; then an agent's request knows whether its project exists.
static KNOWN_PROJECTS: Mutex<Option<Vec<String>>> = Mutex::new(None);

/// The fields a request may carry. Anything else is refused, above all a value.
const REQUEST_FIELDS: [&str; 14] = [
    "name",
    "project",
    "environment",
    "path",
    "reason",
    "from",
    "asking_client",
    "new_project",
    "plan",
    "run",
    "env",
    "title",
    "fields",
    "scope",
];

/// Most fields one card may ask for at once (e.g. a username and a password).
pub const MAX_FIELDS: usize = 8;

/// How a field's value is entered: masked (`secret`) or plain (`text`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    Text,
    #[default]
    Secret,
}

/// One named field of a multi-value card: a name, an optional label and a kind. Never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TileField {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default)]
    pub kind: FieldKind,
    #[serde(default = "field_required")]
    pub required: bool,
}

fn field_required() -> bool {
    true
}

/// A save request may not repeat these names: each value arrives in its own grant.
pub(crate) fn valueish(key: &str) -> bool {
    let lower = key.to_lowercase();
    [
        "value",
        "secret",
        "password",
        "passphrase",
        "psk",
        "token",
        "held",
        "key",
    ]
    .iter()
    .any(|w| lower.contains(w))
}

/// `catalog`: the whole list (replaces what was known); else one project to add.
fn remember_projects(list: &[Value], catalog: bool) {
    let mut known = KNOWN_PROJECTS.lock().unwrap_or_else(|e| e.into_inner());
    let keys = known.get_or_insert_with(Vec::new);
    if catalog {
        keys.clear();
    }
    for p in list {
        for k in ["id", "name", "slug", "alias"] {
            if let Some(v) = p[k].as_str().filter(|v| !v.is_empty()) {
                keys.push(v.to_lowercase());
            }
        }
    }
}

/// Whether `project` is in the last catalog; `None` when no catalog passed yet.
pub(crate) fn project_known(project: &str) -> Option<bool> {
    let known = KNOWN_PROJECTS.lock().unwrap_or_else(|e| e.into_inner());
    let p = project.to_lowercase();
    known.as_ref().map(|keys| keys.contains(&p))
}

/// A secret name or a project / environment slug: `[A-Za-z0-9_.@-]`, 1-`max`.
pub(crate) fn slug_ok(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-'))
}

/// `/`, `/a/b`, `a/b/` -> `/a/b` (segments like names, not `.`/`..`), at most 512 bytes.
pub(crate) fn request_folder(path: &str) -> Option<String> {
    let t = path.trim().trim_matches('/');
    if t.is_empty() {
        return Some("/".into());
    }
    let segs: Vec<&str> = t.split('/').collect();
    let ok = t.len() < 512
        && segs
            .iter()
            .all(|s| slug_ok(s, 128) && *s != "." && *s != "..");
    ok.then(|| format!("/{}", segs.join("/")))
}

/// What an agent asks for: names, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SecretRequest {
    pub name: String,
    pub project: String,
    pub environment: String,
    pub path: String,
    pub reason: String,
    /// Who asks: the MCP client, with the session it named.
    pub who: String,
    pub new_project: bool,
    /// Steps for Lucina. Empty when the owner asked in words, or an older card.
    pub plan: String,
    /// Program and arguments to run after the secret exists. Empty when there is no tool.
    pub run: Vec<String>,
    /// Environment variable for that program. Empty means `LUCINA_SECRET`.
    pub env_var: String,
    /// A card's own heading, for a multi-value request. Empty when the card says only the name.
    pub title: String,
    /// The named fields this card asks for at once (username + password). Empty for a single secret.
    pub fields: Vec<TileField>,
    /// Where the secret belongs (the account, device or context it is for). Empty when unstated.
    pub scope: String,
}

fn request_error(code: &str, message: &str) -> ApiError {
    ApiError::new(400, code, message)
}

/// One line of at most `max` characters (whitespace collapsed); `None` when empty.
fn request_text(body: &Value, key: &str, max: usize) -> Result<Option<String>, ApiError> {
    let Some(v) = body.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let s = v
        .as_str()
        .ok_or_else(|| request_error("bad_request", &format!("{key} must be a string")))?;
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > max {
        return Err(request_error(
            "bad_request",
            &format!("{key}: at most {max} characters"),
        ));
    }
    // A token shape, or a value Lucina already knows: the agent pasted a secret.
    if !lucina_secrets::redact::detect(&s).is_empty()
        || lucina_secrets::redactor().redact(&s).as_ref() != s
    {
        return Err(request_error(
            "value_refused",
            &format!("{key} looks like it contains a secret: a request names the secret, the owner pastes the value in the app"),
        ));
    }
    Ok((!s.is_empty()).then_some(s))
}

/// Check a request body. Refuses unknown fields (a value above all) and token-like text.
pub fn parse_request(body: &Value) -> Result<SecretRequest, ApiError> {
    let Value::Object(m) = body else {
        return Err(request_error(
            "bad_request",
            "the body must be a JSON object",
        ));
    };
    if let Some(k) = m.keys().find(|k| !REQUEST_FIELDS.contains(&k.as_str())) {
        return Err(if valueish(k) {
            request_error(
                "value_refused",
                "a secret request carries names only: the owner pastes the value in the app",
            )
        } else {
            request_error("bad_request", &format!("unknown field {k:?}"))
        });
    }
    let slug = |key: &str, max: usize| -> Result<String, ApiError> {
        body[key]
            .as_str()
            .map(str::trim)
            .filter(|s| slug_ok(s, max))
            .map(str::to_owned)
            .ok_or_else(|| {
                request_error(
                    "bad_request",
                    &format!("{key}: required, 1-{max} of letters, digits, _ . @ -"),
                )
            })
    };
    let fields = parse_fields(body)?;
    // With fields, the card's name is the first field's unless the body repeats it.
    let name = match body.get("name").filter(|v| !v.is_null()) {
        Some(_) => {
            let n = slug("name", 256)?;
            if !fields.is_empty() && n != fields[0].name {
                return Err(request_error(
                    "bad_request",
                    "name must match the first field's name",
                ));
            }
            n
        }
        None if fields.is_empty() => slug("name", 256)?,
        None => fields[0].name.clone(),
    };
    let project = slug("project", 128)?;
    let environment = slug("environment", 128)?;
    let path = match body.get("path").filter(|v| !v.is_null()) {
        None => "/".to_owned(),
        Some(v) => v.as_str().and_then(request_folder).ok_or_else(|| {
            request_error("bad_request", "path: folders of letters, digits, _ . @ -")
        })?,
    };
    let reason = request_text(body, "reason", 500)?.ok_or_else(|| {
        request_error(
            "bad_request",
            "reason: required, why you need it (1-500 characters)",
        )
    })?;
    let title = request_text(body, "title", 200)?.unwrap_or_default();
    let scope = request_text(body, "scope", 200)?.unwrap_or_default();
    let from = request_text(body, "from", 120)?;
    let client = request_text(body, "asking_client", 32)?.unwrap_or_else(|| "an agent".into());
    let who = match from {
        Some(f) if f != client => format!("{client} ({f})"),
        _ => client,
    };
    let new_project = match body.get("new_project") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(request_error(
                "bad_request",
                "new_project must be true or false",
            ))
        }
    };
    let plan = request_plan(body)?;
    let run = request_run(body)?;
    if !run.is_empty() && plan.is_empty() {
        return Err(request_error(
            "bad_plan",
            "run needs a plan: the steps, then the tool",
        ));
    }
    let env_var = request_env(body)?;
    Ok(SecretRequest {
        name,
        project,
        environment,
        path,
        reason,
        who,
        new_project,
        plan,
        run,
        env_var,
        title,
        fields,
        scope,
    })
}

/// The named fields of a multi-value card: 1-8 unique `[A-Za-z0-9_.@-]` names, a label and a kind
/// each. A value-shaped key (or token-shaped text) is refused. `[]` when the body names none.
fn parse_fields(body: &Value) -> Result<Vec<TileField>, ApiError> {
    let Some(v) = body.get("fields").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    const FIELD_KEYS: [&str; 4] = ["name", "label", "kind", "required"];
    let Value::Array(items) = v else {
        return Err(request_error(
            "bad_request",
            "fields must be a list of objects",
        ));
    };
    if items.is_empty() || items.len() > MAX_FIELDS {
        return Err(request_error(
            "bad_request",
            &format!("fields: 1-{MAX_FIELDS} of them"),
        ));
    }
    let mut out: Vec<TileField> = Vec::with_capacity(items.len());
    for item in items {
        let Value::Object(m) = item else {
            return Err(request_error("bad_request", "each field must be an object"));
        };
        if let Some(k) = m.keys().find(|k| !FIELD_KEYS.contains(&k.as_str())) {
            return Err(if valueish(k) {
                request_error(
                    "value_refused",
                    "a secret field carries a name only: the owner pastes the value in the app",
                )
            } else {
                request_error("bad_request", &format!("unknown field key {k:?}"))
            });
        }
        let name = m
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| slug_ok(s, 256))
            .ok_or_else(|| {
                request_error(
                    "bad_request",
                    "field name: 1-256 of letters, digits, _ . @ -",
                )
            })?
            .to_owned();
        // A name that is a token shape or a value Lucina already knows is a value, not a name.
        if !lucina_secrets::redact::detect(&name).is_empty()
            || lucina_secrets::redactor().redact(&name).as_ref() != name
        {
            return Err(request_error(
                "value_refused",
                "field name looks like it contains a secret: a request names the secret, the owner pastes the value in the app",
            ));
        }
        if out.iter().any(|f| f.name == name) {
            return Err(request_error("bad_request", "fields repeat a name"));
        }
        let label = match m.get("label").filter(|v| !v.is_null()) {
            None => String::new(),
            Some(v) => request_text_value("label", v, 120)?.unwrap_or_default(),
        };
        let kind = match m.get("kind").filter(|v| !v.is_null()) {
            None => FieldKind::default(),
            Some(v) => {
                let s = v
                    .as_str()
                    .ok_or_else(|| request_error("bad_request", "field kind must be a string"))?;
                match s.to_ascii_lowercase().as_str() {
                    "text" => FieldKind::Text,
                    "secret" => FieldKind::Secret,
                    _ => return Err(request_error("bad_request", "field kind: text or secret")),
                }
            }
        };
        let required = match m.get("required").filter(|v| !v.is_null()) {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return Err(request_error(
                    "bad_request",
                    "field required must be true or false",
                ))
            }
        };
        out.push(TileField {
            name,
            label,
            kind,
            required,
        });
    }
    Ok(out)
}

/// A one-line string from an already-checked field value: whitespace collapsed, capped, and refused
/// when it looks like a token or a secret Lucina knows. Mirrors [`request_text`] for nested values.
fn request_text_value(key: &str, v: &Value, max: usize) -> Result<Option<String>, ApiError> {
    let s = v
        .as_str()
        .ok_or_else(|| request_error("bad_request", &format!("{key} must be a string")))?;
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > max {
        return Err(request_error(
            "bad_request",
            &format!("{key}: at most {max} characters"),
        ));
    }
    if !lucina_secrets::redact::detect(&s).is_empty()
        || lucina_secrets::redactor().redact(&s).as_ref() != s
    {
        return Err(request_error(
            "value_refused",
            &format!("{key} looks like it contains a secret: a request names the secret, the owner pastes the value in the app"),
        ));
    }
    Ok((!s.is_empty()).then_some(s))
}

// ---------------------------------------------------------------- multi-value tile save

/// One field of a tile save: its name, the owner-signed grant it carries, and the value (a
/// `SecretValue`, or a held id). The value never reaches a sink; it leaves once, in that field's
/// broker relay.
pub struct TileSaveField {
    pub name: String,
    pub grant: String,
    pub value: Option<SecretValue>,
    pub held: Option<String>,
}

/// A save for an open multi-value card: one grant (and value) per named field, plus the queue id.
pub struct TileSave {
    pub request: String,
    pub overwrite: bool,
    pub create_folder: bool,
    pub fields: Vec<TileSaveField>,
}

/// The keys a tile save may carry. A top-level value is refused: values live only inside a field.
const TILE_FIELDS: [&str; 4] = ["request", "overwrite", "createFolder", "fields"];

/// Check a tile save body. Refuses unknown fields and any top-level value; a field's value stays here.
pub fn parse_tile_save(body: &Value) -> Result<TileSave, ApiError> {
    let Value::Object(m) = body else {
        return Err(request_error(
            "bad_request",
            "the body must be a JSON object",
        ));
    };
    if let Some(k) = m.keys().find(|k| !TILE_FIELDS.contains(&k.as_str())) {
        return Err(if valueish(k) {
            request_error(
                "value_refused",
                "a tile save carries values only inside its fields, each under its own grant",
            )
        } else {
            request_error("bad_request", &format!("unknown field {k:?}"))
        });
    }
    let request = m
        .get("request")
        .and_then(Value::as_str)
        .filter(|r| (8..=64).contains(&r.len()))
        .ok_or_else(|| request_error("bad_request", "request: required"))?
        .to_owned();
    let flag = |k: &str| match m.get(k) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(request_error(
            "bad_request",
            &format!("{k} must be true or false"),
        )),
    };
    let overwrite = flag("overwrite")?;
    let create_folder = flag("createFolder")?;
    let items = match m.get("fields").filter(|v| !v.is_null()) {
        Some(Value::Array(items)) => items,
        _ => {
            return Err(request_error(
                "bad_request",
                "fields: required, a list of the values to store",
            ))
        }
    };
    if items.is_empty() || items.len() > MAX_FIELDS {
        return Err(request_error(
            "bad_request",
            &format!("fields: 1-{MAX_FIELDS} of them"),
        ));
    }
    const SAVE_KEYS: [&str; 4] = ["name", "grant", "held", "value"];
    let mut fields: Vec<TileSaveField> = Vec::with_capacity(items.len());
    let mut names: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        let Value::Object(m) = item else {
            return Err(request_error("bad_request", "each field must be an object"));
        };
        if let Some(k) = m.keys().find(|k| !SAVE_KEYS.contains(&k.as_str())) {
            return Err(if valueish(k) {
                request_error("value_refused", "a field carries one value, under `value`")
            } else {
                request_error("bad_request", &format!("unknown field key {k:?}"))
            });
        }
        let name = m
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| slug_ok(s, 256))
            .ok_or_else(|| {
                request_error(
                    "bad_request",
                    "field name: 1-256 of letters, digits, _ . @ -",
                )
            })?
            .to_owned();
        if names.contains(&name) {
            return Err(request_error("bad_request", "fields repeat a name"));
        }
        let grant = m
            .get("grant")
            .and_then(Value::as_str)
            .filter(|g| g.starts_with("g1.") && g.len() <= 4096)
            .ok_or_else(|| request_error("bad_request", "field grant is required"))?
            .to_owned();
        let held = m
            .get("held")
            .and_then(Value::as_str)
            .filter(|h| h.len() <= 64)
            .map(str::to_owned);
        let value = match (m.get("value"), &held) {
            (Some(Value::String(v)), None) if !v.is_empty() && v.len() <= 65_536 => {
                Some(SecretValue::new(v.clone()))
            }
            (Some(Value::String(_)), None) => {
                return Err(request_error("bad_request", "field value: 1-65536 bytes"))
            }
            (None, Some(_)) => None,
            _ => return Err(request_error("bad_request", "give value or held, not both")),
        };
        names.push(name.clone());
        fields.push(TileSaveField {
            name,
            grant,
            value,
            held,
        });
    }
    Ok(TileSave {
        request,
        overwrite,
        create_folder,
        fields,
    })
}

/// A field write's answer: the broker's JSON, or `(code, message)` when it failed.
pub type WriteReply = Result<Value, (String, String)>;

/// The future one [`TileWriter::write`] returns.
pub type TileWrite<'a> = Pin<Box<dyn Future<Output = WriteReply> + Send + 'a>>;

/// Writes one field of a tile to the store. Real saves go to the broker; a test can fake it.
pub trait TileWriter {
    fn write<'a>(
        &'a self,
        grant: &'a str,
        value: Option<&'a SecretValue>,
        held: Option<&'a str>,
    ) -> TileWrite<'a>;
}

/// The broker-backed writer: one `grant` call per field over the unix socket.
pub struct BrokerTileWriter<'a> {
    pub socket: &'a Path,
    pub token: &'a SecretValue,
}

impl TileWriter for BrokerTileWriter<'_> {
    fn write<'a>(
        &'a self,
        grant: &'a str,
        value: Option<&'a SecretValue>,
        _held: Option<&'a str>,
    ) -> TileWrite<'a> {
        Box::pin(async move {
            let mut req =
                json!({"token": self.token.expose_secret(), "op": "grant", "grant": grant});
            if let Some(v) = value {
                req["value"] = json!(v.expose_secret());
            }
            broker_call(self.socket, req).await
        })
    }
}

/// Store every field of an open tile, then close it. A field's value never reaches a sink: it is
/// relayed to the broker and learned only in the redactor, under its name.
pub async fn store_tile(st: &crate::AppState, save: TileSave) -> Result<Value, ApiError> {
    let tile = st.secret_requests.tile(&save.request).ok_or_else(|| {
        ApiError::new(410, "request_closed", "that secret card is no longer open")
    })?;
    if tile.project.is_empty() || tile.environment.is_empty() {
        return Err(request_error(
            "bad_request",
            "the card named no project or environment",
        ));
    }
    for f in &save.fields {
        if !tile.fields.iter().any(|t| t.name == f.name) {
            return Err(request_error(
                "bad_request",
                &format!("{} isn't one of this card's fields", f.name),
            ));
        }
    }
    for t in tile.fields.iter().filter(|t| t.required) {
        if !save.fields.iter().any(|f| f.name == t.name) {
            return Err(request_error(
                "bad_request",
                &format!("{}: this field is required", t.name),
            ));
        }
    }
    let token = st.cfg.broker.token()?;
    let writer = BrokerTileWriter {
        socket: &st.cfg.broker.socket,
        token: &token,
    };
    let purposes = st.secrets.as_ref().and_then(|s| s.config().purposes_path());
    let mut results: Vec<Value> = Vec::with_capacity(save.fields.len());
    for field in &save.fields {
        let answer = writer
            .write(&field.grant, field.value.as_ref(), field.held.as_deref())
            .await;
        let mut record = grant_record(&field.grant);
        match &answer {
            Ok(_) => record["outcome"] = json!("ok"),
            Err((code, _)) => {
                record["outcome"] = json!("error");
                record["error"] = json!(code);
            }
        }
        record_grant(&grants_file(&st.cfg.data_dir), &record);
        let result = answer.map_err(|(c, m)| broker_error(&c, &m))?;
        if let Some(v) = &field.value {
            if let Err(why) =
                lucina_secrets::redactor().try_register(&field.name, v.expose_secret())
            {
                tracing::warn!(name = %field.name, error = %why, "saved field not registered with the redactor");
            }
        }
        if let Some(id) = &field.held {
            st.held_secrets.drop_id(id);
        }
        let text = receipt_text(&result);
        let _ = lucina_item(&st.timeline, &format!("✅ {text}"), "secret_receipt", None);
        if let (Some(path), Some(reason)) = (
            purposes.as_ref(),
            st.secret_requests
                .open_reason(Some(&save.request), &field.name),
        ) {
            let project = result["project"]["name"]
                .as_str()
                .or(result["project"]["slug"].as_str())
                .unwrap_or("?");
            let place = format!(
                "{project} / {} / {}",
                result["environment"].as_str().unwrap_or("?"),
                result["path"].as_str().unwrap_or("/")
            );
            let _ = lucina_secrets::purpose::record(
                path,
                &field.name,
                &reason,
                &place,
                &lucina_store::timeutil::now_iso(),
            );
        }
        results.push(json!({
            "name": field.name,
            "fingerprint": result["fingerprint"],
            "action": result["action"],
        }));
    }
    // All fields stored (or the caller's grants are spent): close the card and post the next.
    let next = st.secret_requests.tile_submitted(&save.request, &results);
    let mut out = json!({"status": "saved", "request": save.request, "results": results});
    out["nextItemId"] = json!(next);
    lucina_secrets::redactor().redact_json(&mut out);
    Ok(out)
}

/// The steps, with their line breaks. Empty when the agent sent none.
fn request_plan(body: &Value) -> Result<String, ApiError> {
    let Some(v) = body.get("plan").filter(|v| !v.is_null()) else {
        return Ok(String::new());
    };
    let s = v
        .as_str()
        .ok_or_else(|| request_error("bad_request", "plan must be a string"))?;
    if s.trim().is_empty() {
        return Ok(String::new());
    }
    lucina_secrets::plan::check(s)
        .map(|p| p.steps)
        .map_err(|e| request_error("bad_plan", &e.0))
}

/// The program and its arguments. Empty when the agent named no tool.
fn request_run(body: &Value) -> Result<Vec<String>, ApiError> {
    let Some(v) = body.get("run").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = v else {
        return Err(request_error(
            "bad_request",
            "run must be a list of strings",
        ));
    };
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let mut argv = Vec::new();
    for item in items {
        let Some(s) = item.as_str() else {
            return Err(request_error(
                "bad_request",
                "run must be a list of strings",
            ));
        };
        argv.push(s.to_owned());
    }
    lucina_secrets::plan::check_run(&argv).map_err(|e| request_error("bad_plan", &e.0))?;
    Ok(argv)
}

fn request_env(body: &Value) -> Result<String, ApiError> {
    match request_text(body, "env", 40)? {
        None => Ok(String::new()),
        Some(s) => {
            lucina_secrets::plan::check_env(&s).map_err(|e| request_error("bad_plan", &e.0))?;
            Ok(s)
        }
    }
}

/// Names, a plan, and a program. The value is not in the body.
pub fn parse_run(body: &Value) -> Result<lucina_secrets::plan::Job, ApiError> {
    const FIELDS: [&str; 9] = [
        "name",
        "project",
        "environment",
        "path",
        "plan",
        "run",
        "env",
        "from",
        "asking_client",
    ];
    let Value::Object(m) = body else {
        return Err(request_error(
            "bad_request",
            "the body must be a JSON object",
        ));
    };
    if let Some(k) = m.keys().find(|k| !FIELDS.contains(&k.as_str())) {
        return Err(request_error(
            "bad_request",
            &format!("unknown field {k:?}"),
        ));
    }
    let slug = |key: &str, max: usize| -> Result<String, ApiError> {
        body[key]
            .as_str()
            .map(str::trim)
            .filter(|s| slug_ok(s, max))
            .map(str::to_owned)
            .ok_or_else(|| {
                request_error(
                    "bad_request",
                    &format!("{key}: required, 1-{max} of letters, digits, _ . @ -"),
                )
            })
    };
    let name = slug("name", 256)?;
    let project = slug("project", 128)?;
    let environment = slug("environment", 128)?;
    let path = match body.get("path").filter(|v| !v.is_null()) {
        None => "/".to_owned(),
        Some(v) => v.as_str().and_then(request_folder).ok_or_else(|| {
            request_error("bad_request", "path: folders of letters, digits, _ . @ -")
        })?,
    };
    let plan = request_plan(body)?;
    if plan.is_empty() {
        return Err(request_error(
            "bad_plan",
            "plan: required, the steps Lucina follows",
        ));
    }
    let argv = request_run(body)?;
    if argv.is_empty() {
        return Err(request_error(
            "bad_plan",
            "run: the program and its arguments",
        ));
    }
    let env_var = request_env(body)?;
    let env_var = if env_var.is_empty() {
        "LUCINA_SECRET".to_owned()
    } else {
        env_var
    };
    Ok(lucina_secrets::plan::Job {
        name,
        project,
        environment,
        path,
        env_var,
        argv,
    })
}

fn secret_run_error(e: lucina_secrets::SecretError) -> ApiError {
    let mut message = e.to_string();
    lucina_secrets::redactor().redact_string(&mut message);
    let (status, code) = match &e {
        // Not the gateway's `not_found` (a missing route): secretary-server rewrites that code to
        // "the secretary API lacks this route", which hid a missing secret on 2026-12-11.
        lucina_secrets::SecretError::NotFound(_) => (404, "secret_not_found"),
        lucina_secrets::SecretError::Denied(..) => (403, "denied"),
        // secretary-server keeps 403 out_of_scope as 403 out_of_scope instead of
        // rewriting it to "Lucina rejected the server's credentials", so the owner
        // reads which folder the policy closed rather than a broken-credentials lie.
        lucina_secrets::SecretError::OutOfScope(_) => (403, "out_of_scope"),
        lucina_secrets::SecretError::Unauthorized(_) => (401, "unauthorized"),
        lucina_secrets::SecretError::BadRef(_) => (400, "bad_request"),
        _ => (502, "run_failed"),
    };
    ApiError::new(status, code, &message)
}

/// Find the named secret and start the program. The answer is the exit code
/// and the program's text with the value removed. The caller gets that answer.
/// The owner's chat does not: a "Ran …" line there is pushed to his phone.
pub async fn run(st: &crate::AppState, body: &Value) -> Result<Value, ApiError> {
    let job = parse_run(body)?;
    let store = st.secrets.as_ref().ok_or_else(|| {
        ApiError::new(
            503,
            "secrets_unconfigured",
            "Lucina secrets is not configured",
        )
    })?;
    let reference = lucina_secrets::SecretRef::parse(&job.reference()).map_err(secret_run_error)?;
    let value = store
        .resolve(&reference, "secret_run")
        .await
        .map_err(secret_run_error)?;
    let outcome = lucina_secrets::plan::run_command(&job.name, &value, &job.env_var, &job.argv)
        .map_err(|e| ApiError::new(400, "bad_plan", &e.0))?;
    let mut out = json!({
        "name": job.name,
        "project": job.project,
        "environment": job.environment,
        "path": job.path,
        "command": job.command(),
        "exit": outcome.exit,
        "output": outcome.output,
    });
    lucina_secrets::redactor().redact_json(&mut out);
    tracing::info!(name = %job.name, command = %job.command(), exit = outcome.exit, "secret found and the tool ran");
    Ok(out)
}

/// The card: Lucina's text and its buttons. `missing`: offer "Create project".
pub(crate) fn request_card(r: &SecretRequest, known: Option<bool>) -> (String, Vec<Value>, bool) {
    if r.project.is_empty() || r.environment.is_empty() {
        // The owner's own request without a place: the card (or the sheet) asks for it.
        let mut payload = json!({"mode": "save"});
        if !r.name.is_empty() {
            payload["name"] = json!(r.name);
        }
        let label = if r.name.is_empty() {
            "Add secret".to_owned()
        } else {
            format!("Add {}", r.name)
        };
        let text = format!("🔐 {label}");
        let actions = vec![
            json!({"id": "secret-request", "label": label, "emoji": "🔐", "kind": "secret", "payload": payload}),
            json!({"id": "secret-request-dismiss", "label": "Not now", "kind": "dismiss", "payload": {}}),
        ];
        return (text, actions, false);
    }
    let place = format!("{} / {} / {}", r.project, r.environment, r.path);
    let missing = known == Some(false) || (known.is_none() && r.new_project);
    let multi = r.fields.len() > 1;
    let mut text = if multi {
        let names: Vec<&str> = r.fields.iter().map(|f| f.name.as_str()).collect();
        format!(
            "🔐 {} asks for {} secrets in Infisical {place}: {}.\nWhy: {}\nTap \"Add {}\" and paste them: they go straight to Infisical, never to {}, this chat or my memory.",
            r.who,
            r.fields.len(),
            names.join(", "),
            r.reason,
            r.name,
            r.who
        )
    } else {
        format!(
            "🔐 {} asks for the secret `{}` in Infisical {place}.\nWhy: {}\nTap \"Add {}\" and paste the value: it goes straight to Infisical, never to {}, this chat or my memory.",
            r.who, r.name, r.reason, r.name, r.who
        )
    };
    if !r.title.is_empty() {
        text.push_str(&format!("\n{}", r.title));
    }
    if multi {
        text.push_str("\nFields:");
        for f in &r.fields {
            text.push_str(&format!("\n- {}", f.name));
            if !f.label.is_empty() {
                text.push_str(&format!(" — {}", f.label));
            }
            if !f.required {
                text.push_str(" (optional)");
            }
        }
    }
    if !r.scope.is_empty() {
        text.push_str(&format!("\nContext / scope: {}", r.scope));
    }
    if known == Some(false) {
        text.push_str(&format!(
            "\nThe project {} isn't in your Infisical yet: create it first.",
            r.project
        ));
    } else if missing {
        text.push_str(&format!("\nThe project {} may not exist yet.", r.project));
    }
    if !r.plan.is_empty() {
        text.push_str("\nPlan:\n");
        text.push_str(&r.plan);
    }
    if !r.run.is_empty() {
        text.push_str("\nAfter Lucina secrets has it, the agent can ask her to run `");
        text.push_str(&r.run.join(" "));
        text.push_str(
            "`. Lucina secrets supplies the value to that program. It does not come back.",
        );
    }
    // `target` too: sheets bundled before 2026-11-01 (the Mac app's) match `project` by id only,
    // but resolve a target by slug or name; newer sheets ignore it when `project` is set.
    let target = format!(
        "{}/{}{}",
        r.project,
        r.environment,
        if r.path == "/" { "" } else { &r.path }
    );
    let mut action = json!({
        "id": "secret-request",
        "label": format!("Add {}", r.name),
        "emoji": "🔐",
        "kind": "secret",
        "payload": {"mode": "save", "name": r.name, "project": r.project,
                    "environment": r.environment, "path": r.path, "target": target},
    });
    // New clients render one input per field (and the card's title); old sheets read only `name`.
    if !r.fields.is_empty() {
        let fields: Vec<Value> = r
            .fields
            .iter()
            .map(|f| {
                json!({"name": f.name, "label": f.label, "kind": f.kind, "required": f.required})
            })
            .collect();
        action["payload"]["fields"] = json!(fields);
    }
    if !r.title.is_empty() {
        action["payload"]["title"] = json!(r.title);
    }
    if !r.scope.is_empty() {
        action["payload"]["scope"] = json!(r.scope);
    }
    let mut actions = vec![action];
    if missing {
        actions.push(json!({
            "id": "secret-request-project",
            "label": format!("Create project {}", r.project),
            "emoji": "🗂️",
            "kind": "secret",
            "payload": {"mode": "project", "projectName": r.project},
        }));
    }
    actions.push(json!({"id": "secret-request-dismiss", "label": "Not now", "kind": "dismiss", "payload": {}}));
    (text, actions, missing)
}

// ---------------------------------------------------------------- "salva un segreto"

/// The owner's "salva un segreto" / "add a secret" in words: what he named, nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SecretWords {
    pub names: Vec<String>,
    pub project: Option<String>,
    pub environment: Option<String>,
    pub path: Option<String>,
    /// The words after a name look like a value: this message must not be recorded.
    pub value_suspect: bool,
}

/// What may come before the verb.
const WORDS_LEAD: &[&str] = &[
    "lucina", "ehi", "hey", "ciao", "ok", "okay", "puoi", "potresti", "riesci", "a", "can",
    "could", "would", "you", "please", "per", "favore", "piacere", "voglio", "vorrei", "devo",
    "fammi", "i", "want", "need", "to", "kan", "du", "vil", "gerne", "jeg",
];
const WORDS_VERB: &[&str] = &[
    "salva",
    "salvare",
    "salvami",
    "aggiungi",
    "aggiungere",
    "aggiungimi",
    "inserisci",
    "inserire",
    "memorizza",
    "memorizzare",
    "conserva",
    "conservare",
    "registra",
    "registrare",
    "save",
    "add",
    "store",
    "enter",
    "gem",
    "tilføj",
];
const WORDS_ARTICLE: &[&str] = &[
    "un", "uno", "una", "il", "lo", "la", "i", "gli", "due", "tre", "nuovo", "mio", "a", "an",
    "the", "my", "new", "two", "three", "en", "ny", "min",
];
const WORDS_NOUN: &[&str] = &[
    "segreto",
    "segreti",
    "secret",
    "secrets",
    "hemmelighed",
    "hemmeligheder",
];
/// Words that join the names and the place.
const WORDS_JOIN: &[&str] = &[
    "e", "and", "og", "poi", "then", "in", "nel", "nella", "su", "sul", "sulla", "di", "del",
    "della", "dell", "il", "la", "lo", "l", "a", "al", "alla", "to", "into", "on", "at", "the",
    "my", "qui", "here", "per", "favore", "please", "i", "dem",
];
const WORDS_NAME_MARK: &[&str] = &[
    "chiamato", "chiamata", "nome", "named", "called", "name", "kaldet", "navn",
];
const WORDS_PROJECT_MARK: &[&str] = &["progetto", "project", "projekt"];
const WORDS_ENV_MARK: &[&str] = &["ambiente", "env", "environment", "miljø"];
const WORDS_PATH_MARK: &[&str] = &["cartella", "folder", "path", "percorso", "mappe"];
/// A purpose in free words: "per il wifi di casa", "for the home Wi-Fi".
const WORDS_FOR: &[&str] = &["per", "for", "til"];

/// A secret's name written as one: `WIFI_PSK`, `API.KEY-2` (at least one capital, no lowercase).
fn looks_like_name(w: &str) -> bool {
    slug_ok(w, 256)
        && w.len() >= 2
        && w.bytes().any(|b| b.is_ascii_uppercase())
        && !w.bytes().any(|b| b.is_ascii_lowercase())
}

/// `project/env[/folder]`.
fn parse_place(w: &str) -> Option<(String, String, String)> {
    let mut parts = w.trim_matches('/').splitn(3, '/');
    let project = parts.next().filter(|p| slug_ok(p, 128))?;
    let env = parts.next().filter(|e| slug_ok(e, 128))?;
    let path = request_folder(parts.next().unwrap_or("/"))?;
    Some((project.to_owned(), env.to_owned(), path))
}

/// "salva un segreto", "save the secret WIFI_PSK in lucinaos/prod", "aggiungi due segreti A e B
/// nel progetto lucinaos ambiente prod", "add a secret for the Wi-Fi". `None` for anything else
/// ("come salvo un segreto?", "add a secret santa to my list"), which goes on to the normal turn.
pub fn secret_words(text: &str) -> Option<SecretWords> {
    let raw: Vec<&str> = text
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| ",.;:!?\"'`«»()[]".contains(c)))
        .filter(|w| !w.is_empty())
        .collect();
    if raw.len() > 24 {
        return None;
    }
    let lower: Vec<String> = raw.iter().map(|w| w.to_lowercase()).collect();
    let is = |list: &[&str], i: usize| lower.get(i).is_some_and(|w| list.contains(&w.as_str()));
    let mut i = 0;
    while i < raw.len() && !is(WORDS_VERB, i) {
        if !is(WORDS_LEAD, i) {
            return None;
        }
        i += 1;
    }
    if !is(WORDS_VERB, i) {
        return None;
    }
    i += 1;
    while is(WORDS_ARTICLE, i) {
        i += 1;
    }
    if !is(WORDS_NOUN, i) {
        return None;
    }
    i += 1;
    let mut out = SecretWords::default();
    let mut after_name = false;
    // The word right after the noun may be a lowercase name: "salva il segreto wifi".
    let bare_name = i < raw.len()
        && slug_ok(raw[i], 256)
        && !is(WORDS_JOIN, i)
        && !is(WORDS_FOR, i)
        && !is(WORDS_NAME_MARK, i)
        && !is(WORDS_PROJECT_MARK, i)
        && !is(WORDS_ENV_MARK, i)
        && !is(WORDS_PATH_MARK, i);
    if bare_name {
        out.names.push(raw[i].to_owned());
        after_name = true;
        i += 1;
    }
    while i < raw.len() {
        let w = raw[i];
        if is(WORDS_FOR, i)
            && out.names.is_empty()
            && !lower[i + 1..]
                .iter()
                .any(|w| WORDS_PROJECT_MARK.contains(&w.as_str()))
        {
            // A purpose in his words: the card asks for the name.
            let place = raw[i + 1..].iter().find_map(|w| parse_place(w));
            if let Some((p, e, f)) = place {
                out.project = Some(p);
                out.environment = Some(e);
                out.path = Some(f);
            }
            return Some(out);
        }
        let marked = |list: &[&str]| is(list, i) && raw.get(i + 1).is_some_and(|n| slug_ok(n, 256));
        if marked(WORDS_NAME_MARK) {
            out.names.push(raw[i + 1].to_owned());
            after_name = true;
            i += 2;
        } else if marked(WORDS_PROJECT_MARK) {
            out.project = Some(raw[i + 1].to_owned());
            after_name = false;
            i += 2;
        } else if marked(WORDS_ENV_MARK) {
            out.environment = Some(raw[i + 1].to_owned());
            after_name = false;
            i += 2;
        } else if is(WORDS_PATH_MARK, i)
            && raw.get(i + 1).is_some_and(|n| request_folder(n).is_some())
        {
            out.path = request_folder(raw[i + 1]);
            after_name = false;
            i += 2;
        } else if let Some((p, e, f)) = w.contains('/').then(|| parse_place(w)).flatten() {
            out.project = Some(p);
            out.environment = Some(e);
            out.path = Some(f);
            after_name = false;
            i += 1;
        } else if is(WORDS_JOIN, i) {
            after_name = false;
            i += 1;
        } else if looks_like_name(w) {
            out.names.push(w.to_owned());
            after_name = true;
            i += 1;
        } else if after_name {
            // `NAME value`: he typed the value in chat.
            out.value_suspect = true;
            i += 1;
        } else {
            return None;
        }
    }
    out.names.dedup();
    Some(out)
}

/// Talk about storing a secret in other words than [`secret_words`] ("salvami la password del
/// Wi-Fi", "ask me for the OpenAI key"), or a request for the card itself: the card asked for by
/// naming a secret ("open the secret card for the Discord token") or by naming the card together
/// with what goes in it ("show me the card for the Stripe key"): a short tool loop decides what it
/// means (chat `secret_turn`). "show me the wifi password" is neither; the normal turn answers it.
pub fn secret_talk(text: &str) -> bool {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() > 40 {
        return false;
    }
    // Counts with a storing verb or an offer.
    const STRONG_NOUNS: &[&str] = &[
        "password",
        "passwd",
        "passphrase",
        "psk",
        "token",
        "segreto",
        "segreti",
        "secret",
        "secrets",
        "credenziali",
        "credentials",
        "credential",
        "apikey",
        "pwd",
        "pin",
        "passcode",
        "hemmelighed",
        "adgangskode",
    ];
    // Counts only with an offer: "add the key points" is not a secret.
    const WEAK_NOUNS: &[&str] = &["key", "keys", "chiave", "chiavi", "nøgle", "nøglen"];
    const VERBS: &[&str] = &[
        "salva",
        "salvami",
        "salvala",
        "salvalo",
        "salvarla",
        "salvarlo",
        "salvare",
        "memorizza",
        "memorizzala",
        "aggiungi",
        "inserisci",
        "conserva",
        "conservala",
        "registra",
        "chiedimi",
        "save",
        "store",
        "add",
        "gem",
        "tilføj",
        "move",
        "sposta",
        "spostala",
        "spostalo",
        "flyt",
    ];
    // He hands one over (matched on the words joined by spaces, so "here's" is "here s").
    const OFFERS: &[&str] = &[
        "give you",
        "gibe you",
        "giv you",
        "send you",
        "pass you",
        "let me give",
        "let me gibe",
        "let me send",
        "let me paste",
        "here is the",
        "here is my",
        "here s the",
        "here s my",
        "i ll send",
        "i will send",
        "i have the",
        "paste it",
        "i paste",
        "so i paste",
        "ti do",
        "ti passo",
        "ti mando",
        "ti incollo",
        "te la do",
        "te la passo",
        "ask me for",
        "giver dig",
        "giv dig",
        "sender dig",
    ];
    const QUESTION: &[&str] = &[
        "come", "how", "why", "perché", "perche", "cosa", "what", "dove", "where", "quale",
        "which", "hvordan",
    ];
    // He asks for the card itself instead of handing the value over. Not "ask": "ask me for" is
    // already an offer, and "ask him about the token" is no card.
    const REQUEST_VERBS: &[&str] = &[
        "prompt", "request", "open", "show", "pop", "bring", "apri", "aprimi", "mostra",
        "mostrami", "richiedi", "åbn", "vis",
    ];
    // The card under its other names, only together with a noun: "open the card for the key".
    const CARD_WORDS: &[&str] = &[
        "card", "cards", "tile", "tiles", "prompt", "scheda", "schede", "kort", "kortet",
    ];
    // The word that says what the card is for on its own: "open the secret card".
    const SECRET_WORD: &[&str] = &["secret", "secrets", "segreto", "segreti", "hemmelighed"];
    // STRONG_NOUNS without "pin", "pwd", "psk" and "passcode", which "open" and "show" meet in
    // other meanings: "open the map and drop a pin".
    const REQUEST_NOUNS: &[&str] = &[
        "secret",
        "secrets",
        "password",
        "passphrase",
        "token",
        "credentials",
        "credential",
        "apikey",
        "segreto",
        "adgangskode",
        "hemmelighed",
    ];
    // A polite request is not a question about secrets: its "?" keeps the card.
    const POLITE: &[&str] = &["can you", "could you", "would you", "puoi", "kan du"];
    let joined = words.join(" ");
    let offer = OFFERS
        .iter()
        .any(|p| format!(" {joined} ").contains(&format!(" {p} ")));
    let infisical = words.contains(&"infisical")
        && words.iter().any(|w| {
            [
                "paste", "tile", "card", "store", "incolla", "kort", "indsæt",
            ]
            .contains(w)
        });
    if offer || infisical {
        let strong = words.iter().any(|w| STRONG_NOUNS.contains(w)) || joined.contains("api key");
        return strong || infisical || words.iter().any(|w| WEAK_NOUNS.contains(w));
    }
    // A request for the card: the verb with a secret named, or with the card named together with
    // the thing that goes in it ("open the card for the Stripe key"). A verb with only "password"
    // or "token" is a wish to see one ("show me the wifi password"), and the normal turn answers it.
    let secret_word = words.iter().any(|w| SECRET_WORD.contains(w));
    let card_noun = words.iter().any(|w| REQUEST_NOUNS.contains(w))
        || joined.contains("api key")
        || words.iter().any(|w| WEAK_NOUNS.contains(w));
    let asked = words.iter().any(|w| REQUEST_VERBS.contains(w))
        && (secret_word || (words.iter().any(|w| CARD_WORDS.contains(w)) && card_noun));
    let polite = POLITE.iter().any(|p| joined.starts_with(&format!("{p} ")));
    // A question about secrets is answered, not a card.
    if (words.first().is_some_and(|w| QUESTION.contains(w)) || text.trim_end().ends_with('?'))
        && !(polite && asked)
    {
        return false;
    }
    let strong = words.iter().any(|w| STRONG_NOUNS.contains(w)) || joined.contains("api key");
    asked || (strong && words.iter().any(|w| VERBS.contains(w)))
}

/// The owner's request in words: its cards in the queue. The reply, the card's item id, and the
/// card's message for the chat response. Never asks for the value in a chat.
pub async fn answer_secret_words(
    st: &crate::AppState,
    words: &SecretWords,
    lang: &str,
) -> (String, Option<String>, Option<Value>) {
    let tx = texts(lang);
    let names: Vec<&str> = if words.names.is_empty() {
        vec![""]
    } else {
        words.names.iter().map(String::as_str).take(10).collect()
    };
    let project = words.project.clone().unwrap_or_default();
    // A project without an environment can't be saved blindly: the card asks for the place.
    let environment = if project.is_empty() {
        String::new()
    } else {
        words.environment.clone().unwrap_or_default()
    };
    let path = words.path.clone().unwrap_or_else(|| "/".to_owned());
    let place = if project.is_empty() || environment.is_empty() {
        None
    } else {
        Some(format!("{project} / {environment} / {path}"))
    };
    let mut first: Option<crate::secret_requests::Asked> = None;
    let mut waiting = 0;
    let mut refused = false;
    for name in &names {
        let bubble = match (name.is_empty(), &place) {
            (false, Some(p)) => tx.words_named.replace("{name}", name).replace("{place}", p),
            (false, None) => tx.words_noplace.replace("{name}", name),
            _ => tx.words_blank.to_owned(),
        };
        let request = SecretRequest {
            name: (*name).to_owned(),
            project: project.clone(),
            environment: environment.clone(),
            path: path.clone(),
            // His own request: the card needs no "who" or "why", and his phone no push.
            reason: String::new(),
            who: String::new(),
            new_project: false,
            plan: String::new(),
            run: Vec::new(),
            env_var: String::new(),
            ..SecretRequest::default()
        };
        match st
            .secret_requests
            .ask(request, Some(bubble.clone()), true)
            .await
        {
            Ok(a) => {
                if a.status != "asked" {
                    waiting += 1;
                }
                if first.is_none() && a.status == "asked" {
                    first = Some(a);
                }
            }
            Err(e) => {
                tracing::warn!(code = %e.code, "owner's secret request refused");
                refused = true;
            }
        }
    }
    let mut reply = String::new();
    if words.value_suspect {
        reply.push_str(tx.words_value);
        reply.push(' ');
    }
    let (item, rich) = match first {
        Some(a) => {
            reply.push_str(a.entry.bubble.as_deref().unwrap_or(""));
            if waiting > 0 {
                reply.push(' ');
                reply.push_str(&tx.words_more.replace("{n}", &waiting.to_string()));
            }
            (a.entry.item_id, a.rich)
        }
        None => {
            // Nothing new on screen: one plain line, so the reply has its item too.
            reply.push_str(if refused {
                tx.words_full
            } else {
                tx.words_waiting
            });
            (
                lucina_item(&st.timeline, &reply, "secret_offer", None),
                None,
            )
        }
    };
    tracing::info!(
        names = names.len(),
        value_suspect = words.value_suspect,
        "owner's secret request answered before the planner"
    );
    (reply, item, rich)
}

/// `POST /api/secretary/secrets/request`: a request by name; a card, or a place in the queue.
pub async fn request(st: &crate::AppState, body: &Value) -> Result<Value, ApiError> {
    crate::secret_requests::ask_body(&st.secret_requests, body).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_run_error_keeps_the_policy_codes_apart() {
        let cases = [
            (
                lucina_secrets::SecretError::OutOfScope(
                    "secret://pokoin/prod/app#POKO_TOKEN".into(),
                ),
                403u16,
                "out_of_scope",
                "secret out of scope: secret://pokoin/prod/app#POKO_TOKEN",
            ),
            (
                lucina_secrets::SecretError::Denied(
                    "secret://lucina/prod/lucina#SUDO_PASSWORD".into(),
                    "looks like a login, sudo or root password (\"sudo\")".into(),
                ),
                403,
                "denied",
                "login, sudo or root",
            ),
            (
                lucina_secrets::SecretError::NotFound("secret://lucina/prod/lucina#NOPE".into()),
                404,
                "secret_not_found",
                "is not set",
            ),
        ];
        for (e, status, code, needle) in cases {
            let err = secret_run_error(e);
            assert_eq!(err.status.as_u16(), status, "{code}");
            assert_eq!(err.code, code);
            assert!(err.message.contains(needle), "{code}: {}", err.message);
        }
    }

    #[test]
    fn secret_command_shapes() {
        for yes in ["/secret", "/secret A b", "  /SECRET\tA b c", "/Secret\nX"] {
            assert!(is_secret_command(yes), "{yes}");
        }
        for no in [
            "/secrets",
            "/secretary",
            "secret A b",
            "hello /secret",
            "/se",
            "",
        ] {
            assert!(!is_secret_command(no), "{no}");
        }
        let c = parse_secret_command("/secret POKO_KEY sk-abc poko/prod/Pokobot");
        assert_eq!(c.name.as_deref(), Some("POKO_KEY"));
        assert_eq!(c.value.unwrap().expose_secret(), "sk-abc");
        assert_eq!(c.target.as_deref(), Some("poko/prod/Pokobot"));
        let c = parse_secret_command("/secret");
        assert!(c.name.is_none() && c.value.is_none());
    }

    #[test]
    fn project_requests() {
        assert_eq!(
            project_request("crea un progetto Infisical per Poko Shorts").as_deref(),
            Some("Poko Shorts")
        );
        assert_eq!(
            project_request("Create an Infisical project called \"CardRails\".").as_deref(),
            Some("CardRails")
        );
        assert_eq!(
            project_request(
                "Lucina, puoi creare... no: crea nuovo progetto infisical chiamato tradera?"
            )
            .as_deref(),
            Some("tradera")
        );
        assert_eq!(
            project_request("opret et Infisical projekt til Homelab").as_deref(),
            Some("Homelab")
        );
        for no in [
            "come funziona il progetto Infisical?",
            "crea un promemoria per domani",
            "list my Infisical projects",
            "create a project for the gym",
        ] {
            assert_eq!(project_request(no), None, "{no}");
        }
    }

    #[test]
    fn secret_words_shapes() {
        for yes in [
            "salva un segreto",
            "Salva un segreto.",
            "Lucina, salva un segreto",
            "puoi aggiungere un segreto?",
            "add a secret",
            "please store a new secret",
            "can you save a secret",
            "gem en hemmelighed",
            "voglio salvare un segreto",
            "salva un segreto per il wifi di casa",
            "add a secret for the Wi-Fi",
        ] {
            let w = secret_words(yes).unwrap_or_else(|| panic!("{yes}"));
            assert!(w.names.is_empty() && !w.value_suspect, "{yes}: {w:?}");
        }
        for no in [
            "come salvo un segreto?",
            "how do I add a secret",
            "hai un segreto?",
            "salva questo file",
            "add a secret santa to my list",
            "salva la nota segreta",
            "perché salva un segreto?",
            "mi dici un segreto",
            "non salvare un segreto",
            "save the file",
            "",
        ] {
            assert_eq!(secret_words(no), None, "{no}");
        }
        let w = secret_words("salva il segreto GBGO_WIFI_PSK in lucinaos/prod").unwrap();
        assert_eq!(
            w,
            SecretWords {
                names: vec!["GBGO_WIFI_PSK".into()],
                project: Some("lucinaos".into()),
                environment: Some("prod".into()),
                path: Some("/".into()),
                value_suspect: false
            }
        );
        let w = secret_words("aggiungi due segreti A_KEY e B_KEY nel progetto lucinaos ambiente prod cartella gbgo/wifi").unwrap();
        assert_eq!(w.names, ["A_KEY", "B_KEY"]);
        assert_eq!(
            (
                w.project.as_deref(),
                w.environment.as_deref(),
                w.path.as_deref()
            ),
            (Some("lucinaos"), Some("prod"), Some("/gbgo/wifi"))
        );
        assert_eq!(
            secret_words("save a secret called wifi_psk").unwrap().names,
            ["wifi_psk"]
        );
        assert_eq!(
            secret_words("salva il segreto wifi").unwrap().names,
            ["wifi"]
        );
        assert_eq!(
            secret_words("add a secret for poko in poko/prod/bot")
                .unwrap()
                .path
                .as_deref(),
            Some("/bot")
        );
    }

    #[test]
    fn secret_talk_shapes() {
        for yes in ["salvami la password del wifi nel progetto lucinaos", "ti do la API key di OpenAI", "Chiedimi il token di Discord",
                    "ask me for the OpenAI key secret", "store my passphrase for the backup", "gem adgangskode til wifi",
                    "let me gibe you the maps apikey", "let me give you the maps api key", "I'll send you the GitHub token",
                    "here is the openai key", "here's my wifi password", "can you open the card so I paste the Stripe key",
                    "what? no thats not how that works you open a tile so i paste it and you store that ot infisical",
                    "giv dig nøglen til kortet", "ti passo la chiave di Google Maps",
                    "prompt a secret now for the claude key card", "prompt a secret immediately for the anthropic api key",
                    "open the secret card for the discord token", "show me the card for the stripe key",
                    "pop the password card for the wifi", "apri la scheda per la chiave di OpenAI", "vis kortet til adgangskode",
                    "can you open the secret card for the github token?", "prompt for the openai api key",
                    "open a tile for the maps key"] {
            assert!(secret_talk(yes), "{yes}");
        }
        for no in [
            "come salvo una password?",
            "how do I store a token",
            "qual è la chiave del successo",
            "salva la nota",
            "add milk to the list",
            "il token è scaduto",
            "what is a secret",
            "give me the key points of this article",
            "the key to success is patience",
            "what is an api key?",
            "send me the report",
            "here is the plan for tomorrow",
            "where is infisical running?",
            "add the key points to my notes",
            "save this page?",
            "show me the key points",
            "open the map and drop a pin",
            "open the door with the key",
            "prompt me tomorrow about the report",
            "request a refund for the order",
            "what is a secret card?",
            "where is the secret card?",
            "open the notes about password hygiene?",
            "show me the token economy article",
            "show me the wifi password",
            "open the password manager",
            "request a new token from the api",
            "bring the credentials document to the meeting",
        ] {
            assert!(!secret_talk(no), "{no}");
        }
    }

    #[test]
    fn a_value_after_the_name_is_noticed() {
        for suspect in [
            "salva il segreto WIFI_PSK hunter2",
            "salva il segreto wifi hunter2",
            "save a secret called wifi hunter2 in home/prod",
            "add the secret API_KEY abc123 lucinaos/prod",
        ] {
            let w = secret_words(suspect).unwrap_or_else(|| panic!("{suspect}"));
            assert!(w.value_suspect, "{suspect}: {w:?}");
            assert!(
                !format!("{w:?}").contains("hunter2") && !format!("{w:?}").contains("abc123"),
                "{w:?}"
            );
        }
    }

    #[test]
    fn held_values_expire_and_are_bounded() {
        let h = HeldSecrets::default();
        let id = h.hold("sk-value-1");
        assert_eq!(h.get(&id).unwrap().expose_secret(), "sk-value-1");
        for i in 0..(HOLD_MAX + 5) {
            h.hold(&format!("v{i}"));
        }
        assert_eq!(h.len(), HOLD_MAX);
        assert!(h.get(&id).is_none(), "the oldest went first");
        let id = h.hold("x");
        h.drop_id(&id);
        assert!(h.get(&id).is_none());
    }

    #[test]
    fn receipts_name_no_value() {
        let r = json!({"key": "POKO_KEY", "project": {"id": "p1", "name": "Poko"}, "environment": "prod",
                       "path": "/Pokobot", "action": "created", "fingerprint": "ab12cd34"});
        assert_eq!(
            receipt_text(&r),
            "Saved `POKO_KEY` in Poko / prod / /Pokobot (fingerprint ab12cd34)"
        );
    }

    #[test]
    fn grant_records_name_no_value() {
        let payload = json!({"v": 1, "aud": "infisical-brokerd", "jti": "abc123", "iat": 1, "exp": 91,
            "sub": "device:dev_1", "act": "put_secret", "project": "lucina", "environment": "prod",
            "path": "/", "key": "JEV_API_KEY_LUCINA", "caller": "svc-gallery", "overwrite": false,
            "value_sha256": "5e8f", "held": "held-0123456789", "value": "test-secret-value",
            "signature": "test-signature", "token": "test-token"});
        let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let grant = format!(
            "g1.{}.{}",
            b64(&serde_json::to_vec(&payload).unwrap()),
            b64(b"signature-bytes")
        );
        let r = grant_record(&grant);
        assert_eq!(r["op"], "put_secret");
        assert_eq!(r["key"], "JEV_API_KEY_LUCINA");
        assert_eq!(r["caller"], "svc-gallery");
        assert_eq!(
            (
                r["project"].as_str(),
                r["environment"].as_str(),
                r["path"].as_str()
            ),
            (Some("lucina"), Some("prod"), Some("/"))
        );
        let line = r.to_string();
        for leak in [
            "value",
            "5e8f",
            "held",
            "jti",
            "abc123",
            "sub",
            "dev_1",
            "grant",
            "sig",
            "token",
            "test-secret-value",
            "test-signature",
            "test-token",
            &b64(b"signature-bytes"),
        ] {
            assert!(!line.contains(leak), "{leak} in {line}");
        }
        assert_eq!(grant_record("g1.not-base64!.x")["op"], "unknown");
    }

    #[test]
    fn grant_log_is_private_even_when_it_already_exists() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("secret-grants.jsonl");
        std::fs::write(&file, "").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        record_grant(&file, &json!({"op": "catalog", "outcome": "ok"}));
        record_grant(&file, &json!({"op": "put_secret", "outcome": "error"}));
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let text = std::fs::read_to_string(file).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["outcome"], "error");
    }

    fn wifi_request() -> Value {
        json!({"name": "GBGO_WIFI_PSK", "project": "lucinaos", "environment": "prod",
               "reason": "The Galaxy Book Go image joins the home Wi-Fi at boot",
               "from": "gbgo-wifi", "asking_client": "claude-code"})
    }

    #[test]
    fn requests_take_names_and_refuse_values() {
        let r = parse_request(&wifi_request()).unwrap();
        assert_eq!(
            (
                r.name.as_str(),
                r.project.as_str(),
                r.environment.as_str(),
                r.path.as_str()
            ),
            ("GBGO_WIFI_PSK", "lucinaos", "prod", "/")
        );
        assert_eq!(r.who, "claude-code (gbgo-wifi)");
        assert!(!r.new_project);
        let mut b = wifi_request();
        b["path"] = json!("gbgo/wifi/");
        assert_eq!(parse_request(&b).unwrap().path, "/gbgo/wifi");
        for field in ["value", "secretValue", "psk", "Password", "held", "api_key"] {
            let mut b = wifi_request();
            b[field] = json!("hunter2-hunter2");
            let e = parse_request(&b).unwrap_err();
            assert_eq!(e.code, "value_refused", "{field}");
            assert!(!e.message.contains("hunter2"), "{field}");
        }
        let mut b = wifi_request();
        b["extra"] = json!(1);
        assert_eq!(parse_request(&b).unwrap_err().code, "bad_request");
        // A token (or a value Lucina knows) in the reason: the agent pasted a secret.
        let mut b = wifi_request();
        b["reason"] = json!("use sk-abcdefghijklmnop0123456789 for it");
        let e = parse_request(&b).unwrap_err();
        assert_eq!(e.code, "value_refused");
        assert!(!e.message.contains("sk-abc"));
        for (k, v) in [
            ("name", json!("a b")),
            ("name", json!("A/B")),
            ("project", json!("")),
            ("environment", json!(3)),
            ("path", json!("/a/../b")),
            ("reason", json!("  ")),
            ("reason", json!("x".repeat(501))),
            ("new_project", json!("yes")),
        ] {
            let mut b = wifi_request();
            b[k] = v;
            assert_eq!(parse_request(&b).unwrap_err().code, "bad_request", "{k}");
        }
        let mut b = wifi_request();
        b.as_object_mut().unwrap().remove("asking_client");
        b.as_object_mut().unwrap().remove("from");
        assert_eq!(parse_request(&b).unwrap().who, "an agent");
    }

    #[test]
    fn request_cards_open_the_sheet_prefilled() {
        let r = parse_request(&wifi_request()).unwrap();
        let (text, actions, missing) = request_card(&r, Some(true));
        assert!(!missing && actions.len() == 2, "{actions:?}");
        assert!(text.contains("claude-code (gbgo-wifi) asks for the secret `GBGO_WIFI_PSK` in Infisical lucinaos / prod / /"), "{text}");
        let meta = rich_meta(vec![text], actions).expect("a valid rich message");
        let rich = serde_json::to_value(&meta).unwrap();
        let a = &rich["actions"][0];
        assert_eq!(a["kind"], "secret");
        assert_eq!(a["label"], "Add GBGO_WIFI_PSK");
        assert_eq!(
            a["payload"],
            json!({"mode": "save", "name": "GBGO_WIFI_PSK", "project": "lucinaos",
                                         "environment": "prod", "path": "/", "target": "lucinaos/prod"})
        );
        let mut deep = r.clone();
        deep.path = "/gbgo/wifi".into();
        let (_, actions, _) = request_card(&deep, Some(true));
        assert_eq!(actions[0]["payload"]["target"], "lucinaos/prod/gbgo/wifi");
        // A project the last catalog didn't list, or one the agent says is new: "Create project".
        let (text, actions, missing) = request_card(&r, Some(false));
        assert!(missing && text.contains("isn't in your Infisical yet"));
        assert_eq!(
            actions[1]["payload"],
            json!({"mode": "project", "projectName": "lucinaos"})
        );
        assert_eq!(request_card(&r, None).1.len(), 2);
        let mut r2 = r.clone();
        r2.new_project = true;
        assert!(request_card(&r2, None).2);
        assert!(!request_card(&r2, Some(true)).2);
    }

    fn login_request() -> Value {
        json!({"project": "lucina", "environment": "prod", "path": "/mail",
        "reason": "Lucina reads the mailbox",
        "asking_client": "claude-code",
        "title": "Sign in to LucinaMail",
        "scope": "mylucina20 Gmail",
        "fields": [
            {"name": "LUCINAMAIL_USER", "label": "Username", "kind": "text"},
            {"name": "LUCINAMAIL_PASSWORD", "label": "Password"},
        ]})
    }

    #[test]
    fn a_multi_value_card_names_its_fields_not_their_values() {
        let r = parse_request(&login_request()).unwrap();
        // The name defaults to the first field.
        assert_eq!(r.name, "LUCINAMAIL_USER");
        assert_eq!(r.title, "Sign in to LucinaMail");
        assert_eq!(r.scope, "mylucina20 Gmail");
        assert_eq!(r.fields.len(), 2);
        assert_eq!(r.fields[0].kind, FieldKind::Text);
        // kind defaults to secret, and a lone name field with no `required` is required.
        assert_eq!(r.fields[1].kind, FieldKind::Secret);
        assert!(r.fields.iter().all(|f| f.required));
        let (text, actions, _) = request_card(&r, Some(true));
        assert!(text.contains("asks for 2 secrets"), "{text}");
        assert!(
            text.contains("LUCINAMAIL_USER, LUCINAMAIL_PASSWORD"),
            "{text}"
        );
        assert!(text.contains("Context / scope: mylucina20 Gmail"), "{text}");
        assert_eq!(actions[0]["payload"]["fields"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn fields_refuse_values_duplicates_and_a_wrong_leading_name() {
        // A value in a field object: refused, never echoed.
        let mut b = login_request();
        b["fields"][0]["value"] = json!("hunter2");
        let e = parse_request(&b).unwrap_err();
        assert_eq!(e.code, "value_refused");
        assert!(!e.message.contains("hunter2"));
        // A top-level value key: refused.
        let mut b = login_request();
        b["value"] = json!("hunter2");
        let e = parse_request(&b).unwrap_err();
        assert_eq!(e.code, "value_refused");
        // A repeated field name.
        let mut b = login_request();
        b["fields"][1]["name"] = json!("LUCINAMAIL_USER");
        assert_eq!(parse_request(&b).unwrap_err().code, "bad_request");
        // A leading `name` that isn't the first field's.
        let mut b = login_request();
        b["name"] = json!("SOMETHING_ELSE");
        assert_eq!(parse_request(&b).unwrap_err().code, "bad_request");
        // Too many fields.
        let mut b = login_request();
        b["fields"] = json!((0..9)
            .map(|i| json!({"name": format!("K{i}")}))
            .collect::<Vec<_>>());
        assert_eq!(parse_request(&b).unwrap_err().code, "bad_request");
        // A token-shaped title or label looks like a value.
        let mut b = login_request();
        b["title"] = json!("ghp_abcdefghijklmnopqrstuvwxyz0123456789");
        assert_eq!(parse_request(&b).unwrap_err().code, "value_refused");
        let mut b = login_request();
        b["fields"][0]["label"] = json!("sk-abcdefghijklmnop0123456789");
        assert_eq!(parse_request(&b).unwrap_err().code, "value_refused");
        // An unknown field key inside a field.
        let mut b = login_request();
        b["fields"][0]["colour"] = json!("red");
        assert_eq!(parse_request(&b).unwrap_err().code, "bad_request");
    }

    #[test]
    fn a_tile_save_keeps_values_inside_the_fields_under_a_grant() {
        let good = json!({
            "request": "sr-0123456789ab", "overwrite": true,
            "fields": [
                {"name": "LUCINAMAIL_USER", "grant": "g1.abc", "value": "me@example.com"},
                {"name": "LUCINAMAIL_PASSWORD", "grant": "g1.def", "value": "hunter2"},
            ],
        });
        let save = parse_tile_save(&good).unwrap();
        assert_eq!(save.request, "sr-0123456789ab");
        assert!(save.overwrite);
        assert_eq!(save.fields.len(), 2);
        assert_eq!(save.fields[1].name, "LUCINAMAIL_PASSWORD");
        assert_eq!(
            save.fields[1].value.as_ref().unwrap().expose_secret(),
            "hunter2"
        );
        // A top-level value is refused (values live inside a field).
        for (mut b, code) in [
            (
                json!({"request": "sr-0123456789ab", "value": "x", "fields": good["fields"].clone()}),
                "value_refused",
            ),
            (
                json!({"request": "sr-0123456789ab", "fields": []}),
                "bad_request",
            ),
            (
                json!({"request": "sr", "fields": good["fields"].clone()}),
                "bad_request",
            ),
            (
                json!({"request": "sr-0123456789ab", "fields": [{"name":"A","grant":"notg1","value":"x"}]}),
                "bad_request",
            ),
        ] {
            let e = parse_tile_save(&b).err().expect("refused");
            assert_eq!(e.code, code, "{b}");
            b.as_object_mut().unwrap().clear();
        }
    }

    #[test]
    fn catalogs_teach_project_names() {
        remember_projects(
            &[json!({"id": "a1b2", "name": "LucinaOS", "slug": "lucinaos-x1", "alias": null})],
            true,
        );
        assert_eq!(project_known("lucinaos"), Some(true));
        assert_eq!(project_known("LUCINAOS-X1"), Some(true));
        assert_eq!(project_known("poko"), Some(false));
        remember_projects(&[json!({"id": "c3", "name": "Poko"})], false);
        assert_eq!(project_known("poko"), Some(true));
        assert_eq!(project_known("lucinaos"), Some(true));
    }

    #[test]
    fn a_plan_names_the_secret_and_the_tool() {
        let mut body = wifi_request();
        body["plan"] =
            json!("1. Find GBGO_WIFI_PSK in Lucina secrets.\n2. Run lucimail once it is saved.");
        body["run"] = json!(["lucimail", "list"]);
        body["env"] = json!("LUCIMAIL_PASSWORD");
        let r = parse_request(&body).unwrap();
        assert_eq!(r.run, vec!["lucimail".to_string(), "list".to_string()]);
        assert_eq!(r.env_var, "LUCIMAIL_PASSWORD");
        let (text, _, _) = request_card(&r, Some(true));
        assert!(
            text.contains("Plan:\n1. Find GBGO_WIFI_PSK in Lucina secrets"),
            "{text}"
        );
        assert!(text.contains("lucimail list"), "{text}");
        assert!(text.contains("Lucina secrets supplies the value"), "{text}");

        let job = parse_run(&json!({
            "name": "GBGO_WIFI_PSK",
            "project": "lucinaos",
            "environment": "prod",
            "plan": "1. Find GBGO_WIFI_PSK in Lucina secrets.\n2. Run lucimail.",
            "run": ["lucimail", "list"],
        }))
        .unwrap();
        assert_eq!(job.reference(), "secret://lucinaos/prod#GBGO_WIFI_PSK");
        assert_eq!(job.env_var, "LUCINA_SECRET");
        let brief = job.brief("1. Find it in Lucina secrets.\n2. Run lucimail.");
        assert!(brief.contains("secret://lucinaos/prod#GBGO_WIFI_PSK"));
        assert!(brief.contains("Lucina secrets"));
        assert!(!brief.contains("hunter2"));

        let mut bad = body.clone();
        bad["plan"] = json!("1. Find it.\n2. Use sk-abcdefghijklmnop0123456789 now");
        let err = parse_request(&bad).unwrap_err();
        assert_eq!(err.code, "bad_plan");
        assert!(!err.message.contains("sk-abc"));
        bad["plan"] = json!("1. Find it.");
        assert_eq!(parse_request(&bad).unwrap_err().code, "bad_plan");
        bad["plan"] = json!("1. Find GBGO_WIFI_PSK in Lucina secrets.\n2. Run lucimail.");
        bad["run"] = json!(["bash", "-c"]);
        assert_eq!(parse_request(&bad).unwrap_err().code, "bad_plan");
    }

    #[test]
    fn mail_and_outlook_are_not_secrets() {
        for t in [
            "Quick check only: has Giuseppe already SENT an email this morning (28 Oct 2026) from givi@au.dk to Marianne/Arkaitz about CRAFT self-assessment / \"Ecosystem self assessment-tool for replication\"? If you can see Outlook Sent or notes, say yes/no. If you cannot check, say cannot check. One short answer.",
            "Explode outlook in your sandbox",
            "Explore Outlook in your sandbox",
        ] {
            assert!(!is_secret_command(t), "{t}");
            assert_eq!(project_request(t), None, "{t}");
            assert!(lucina_secrets::reveal::classify(t).is_none(), "{t}");
            assert!(lucina_secrets::redact::detect(t).is_empty(), "{t}");
            assert_eq!(lucina_secrets::redactor().redact(t).as_ref(), t, "{t}");
        }
    }
}
