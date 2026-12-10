//! The owner's Bitvavo balance, read-only: `GET /bitvavo/balance`.
//!
//! The owner's exception of 2026-12-09 ("Allow a balance tool") is this one
//! tool: Lucina starts `lucina-trading --json bitvavo-balance` and answers
//! with its JSON. No order, no signal, no other `lucina-trading` command.
//!
//! - `LUCINA_TRADING_BIN` is the absolute path of the program; unset means the
//!   feature is off (503 `bitvavo_unconfigured`). It is the only gate.
//! - The two keys come from Lucina secrets by name:
//!   `LUCINA_BITVAVO_KEY_NAME` (default `Bitvavo_apikey_ID`) and
//!   `LUCINA_BITVAVO_SECRET_NAME` (default `bitvavo_apikey_secret`), at
//!   `LUCINA_BITVAVO_SECRETS_PROJECT` (default `lucina`) /
//!   `LUCINA_BITVAVO_SECRETS_ENVIRONMENT` (default `prod`) /
//!   `LUCINA_BITVAVO_SECRETS_PATH` (default `/`), resolved with
//!   `SecretStore::resolve` under the tool name `bitvavo_balance`.
//! - The program gets `env_clear()` and only those two values, under the fixed
//!   environment names `BITVAVO_API_KEY` and `BITVAVO_API_SECRET` that
//!   `lucina-trading` reads, plus `PATH=/usr/bin:/bin`. Its argv is fixed:
//!   nothing a caller sends reaches it, and a value is never an argument.
//! - 60 s: the process is killed and the answer is 504 `bitvavo_timeout`.
//!   stdout and stderr are read to at most 256 KiB each. A non-zero exit is
//!   502 `bitvavo_failed` with the program's own stderr text.
//! - Before anything leaves this module — the answer, an error message — it has
//!   been through `lucina_secrets::redactor()` and had both values replaced by
//!   `[secret]`. The log holds the exit code and how long it took, never a
//!   value and never the program's text.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::api::ApiError;

/// The environment names `lucina-trading` reads. They are fixed and are not the
/// names the secrets live under (`LUCINA_BITVAVO_KEY_NAME`, `..._SECRET_NAME`).
pub const KEY_ENV: &str = "BITVAVO_API_KEY";
pub const SECRET_ENV: &str = "BITVAVO_API_SECRET";
/// `LUCINA_BITVAVO_KEY_NAME` default: where the owner actually stored the key.
pub const DEFAULT_KEY_NAME: &str = "Bitvavo_apikey_ID";
/// `LUCINA_BITVAVO_SECRET_NAME` default.
pub const DEFAULT_SECRET_NAME: &str = "bitvavo_apikey_secret";
/// `LUCINA_BITVAVO_SECRETS_PROJECT` default.
pub const DEFAULT_PROJECT: &str = "lucina";
/// `LUCINA_BITVAVO_SECRETS_ENVIRONMENT` default.
pub const DEFAULT_ENVIRONMENT: &str = "prod";
/// `LUCINA_BITVAVO_SECRETS_PATH` default: the root of the scope folder.
pub const DEFAULT_PATH: &str = "/";
/// How long the program may run before it is killed.
pub const TIMEOUT: Duration = Duration::from_secs(60);
/// stdout and stderr, each.
const MAX_OUT: usize = 256 * 1024;
/// The only `PATH` the program sees.
const FIXED_PATH: &str = "/usr/bin:/bin";
/// How much of the program's stderr reaches the answer.
const MAX_ERROR_CHARS: usize = 500;

/// `LUCINA_TRADING_BIN`, `LUCINA_BITVAVO_*`: the program and where its keys live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitvavoConfig {
    /// `LUCINA_TRADING_BIN`: absolute path of `lucina-trading`. `None` (unset)
    /// is the feature off — the only gate there is.
    pub bin: Option<PathBuf>,
    /// `LUCINA_BITVAVO_SECRETS_PROJECT` (default `lucina`): the Lucina secrets
    /// project the two keys live in.
    pub project: String,
    /// `LUCINA_BITVAVO_SECRETS_ENVIRONMENT` (default `prod`).
    pub environment: String,
    /// `LUCINA_BITVAVO_SECRETS_PATH` (default `/`): the folder, `/` or `/name/…`.
    pub path: String,
    /// `LUCINA_BITVAVO_KEY_NAME` (default `Bitvavo_apikey_ID`): the name the API
    /// key is stored under. The value still reaches the program as
    /// [`KEY_ENV`].
    pub key_name: String,
    /// `LUCINA_BITVAVO_SECRET_NAME` (default `bitvavo_apikey_secret`): the name
    /// the API secret is stored under, like `key_name` but for [`SECRET_ENV`].
    pub secret_name: String,
    /// How long `lucina-trading` may run. Fixed, never read from the environment.
    pub timeout: Duration,
}

impl Default for BitvavoConfig {
    fn default() -> Self {
        Self {
            bin: None,
            project: DEFAULT_PROJECT.to_owned(),
            environment: DEFAULT_ENVIRONMENT.to_owned(),
            path: DEFAULT_PATH.to_owned(),
            key_name: DEFAULT_KEY_NAME.to_owned(),
            secret_name: DEFAULT_SECRET_NAME.to_owned(),
            timeout: TIMEOUT,
        }
    }
}

/// A project alias or environment slug: `[A-Za-z0-9_-]{1,64}`.
fn slug(get: Option<String>) -> Option<String> {
    let v = get?.trim().to_owned();
    (!v.is_empty()
        && v.len() <= 64
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then_some(v)
}

/// A Lucina secrets folder: `/`, `/bitvavo`, `/bitvavo/live`. `None` for anything
/// else, a shape that reaches outside its folder included: a folder is cleaned,
/// never resolved.
fn folder(get: Option<String>) -> Option<String> {
    let raw = get?.trim().to_owned();
    let mut segments = Vec::new();
    for s in raw.split('/') {
        if s.is_empty() {
            continue;
        }
        if s == "." || s == ".." || s.len() > 64 {
            return None;
        }
        if !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return None;
        }
        segments.push(s);
    }
    if segments.is_empty() {
        return Some(DEFAULT_PATH.to_owned());
    }
    Some(format!("/{}", segments.join("/")))
}

/// A Lucina secrets name: letters, digits and `_ . @ -`, 1..=256 characters.
fn secret_name(get: Option<String>) -> Option<String> {
    let v = get?.trim().to_owned();
    (!v.is_empty()
        && v.len() <= 256
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-')))
    .then_some(v)
}

impl BitvavoConfig {
    pub fn from_lookup(get: &impl Fn(&str) -> Option<String>) -> Self {
        let text = |k: &str| {
            get(k)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        Self {
            bin: text("LUCINA_TRADING_BIN")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute()),
            project: slug(text("LUCINA_BITVAVO_SECRETS_PROJECT"))
                .unwrap_or_else(|| DEFAULT_PROJECT.to_owned()),
            environment: slug(text("LUCINA_BITVAVO_SECRETS_ENVIRONMENT"))
                .unwrap_or_else(|| DEFAULT_ENVIRONMENT.to_owned()),
            path: folder(text("LUCINA_BITVAVO_SECRETS_PATH"))
                .unwrap_or_else(|| DEFAULT_PATH.to_owned()),
            key_name: secret_name(text("LUCINA_BITVAVO_KEY_NAME"))
                .unwrap_or_else(|| DEFAULT_KEY_NAME.to_owned()),
            secret_name: secret_name(text("LUCINA_BITVAVO_SECRET_NAME"))
                .unwrap_or_else(|| DEFAULT_SECRET_NAME.to_owned()),
            timeout: TIMEOUT,
        }
    }

    /// Where the keys are looked for, as the answer and the errors name it.
    fn place(&self) -> String {
        format!("{} / {} / {}", self.project, self.environment, self.path)
    }
}

fn unconfigured(why: &str) -> ApiError {
    ApiError::new(503, "bitvavo_unconfigured", why)
}

/// A key that is not in Lucina secrets: names both configured secret names and
/// their place, and sends the caller to `secret_request`. Never a value.
fn missing(cfg: &BitvavoConfig, name: &str) -> ApiError {
    ApiError::new(
        404,
        "not_found",
        format!(
            "{name} is not in Lucina secrets at {}. Ask the owner with secret_request for \
             {} and {} in that project, environment and folder; the values never come to you.",
            cfg.place(),
            cfg.key_name,
            cfg.secret_name
        ),
    )
}

fn failed(message: impl Into<String>) -> ApiError {
    ApiError::new(502, "bitvavo_failed", message)
}

/// Why Lucina secrets could not hand the key over. A missing one is the
/// `secret_request` answer; the rest keeps the store's own reason, redacted.
fn resolve_error(cfg: &BitvavoConfig, name: &str, e: lucina_secrets::SecretError) -> ApiError {
    if matches!(e, lucina_secrets::SecretError::NotFound(_)) {
        return missing(cfg, name);
    }
    let mut message = e.to_string();
    lucina_secrets::redactor().redact_string(&mut message);
    let (status, code) = match &e {
        lucina_secrets::SecretError::Denied(..) | lucina_secrets::SecretError::OutOfScope(_) => {
            (403, "denied")
        }
        lucina_secrets::SecretError::Unauthorized(_) => (401, "unauthorized"),
        lucina_secrets::SecretError::BadRef(_) => (400, "bad_request"),
        _ => (502, "bitvavo_failed"),
    };
    ApiError::new(
        status,
        code,
        format!("{name}: Lucina secrets did not give it up ({message})"),
    )
}

/// Both values become `[secret]`, then the redactor takes its own known values
/// and any token shape that came with them.
fn scrub(text: &mut String, values: &[&str]) {
    for v in values {
        if !v.is_empty() {
            *text = text.replace(v, "[secret]");
        }
    }
    lucina_secrets::redactor().redact_string(text);
}

fn scrub_json(value: &mut Value, values: &[&str]) {
    match value {
        Value::String(s) => scrub(s, values),
        Value::Array(items) => {
            for item in items {
                scrub_json(item, values);
            }
        }
        Value::Object(fields) => {
            for item in fields.values_mut() {
                scrub_json(item, values);
            }
        }
        _ => {}
    }
}

/// Short enough for an error message, with the values already out.
fn clip(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= MAX_ERROR_CHARS {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(MAX_ERROR_CHARS).collect();
    out.push('…');
    out
}

/// Reads at most [`MAX_OUT`] bytes, draining the rest so the child never blocks on a full pipe.
async fn capped<R: AsyncRead + Unpin>(mut reader: R) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => return kept,
            Ok(n) => {
                if kept.len() < MAX_OUT {
                    let take = (MAX_OUT - kept.len()).min(n);
                    kept.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
}

/// `lucina-trading --json bitvavo-balance`, with nothing but the two keys and
/// a fixed `PATH` in its environment. Killed when it outlives `timeout`.
async fn start(
    bin: &Path,
    key: &str,
    secret: &str,
    timeout: Duration,
) -> Result<(Option<i32>, Vec<u8>, Vec<u8>), ApiError> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("--json").arg("bitvavo-balance");
    cmd.env_clear();
    cmd.env("PATH", FIXED_PATH);
    cmd.env(KEY_ENV, key);
    cmd.env(SECRET_ENV, secret);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| {
        // The reason names the program's path, never its environment.
        tracing::error!(error = %e.kind(), "bitvavo: lucina-trading did not start");
        failed("lucina-trading did not start")
    })?;
    let out = child.stdout.take().expect("stdout is piped");
    let err = child.stderr.take().expect("stderr is piped");
    let job = async move {
        let (stdout, stderr) = tokio::join!(capped(out), capped(err));
        (stdout, stderr, child.wait().await)
    };
    match tokio::time::timeout(timeout, job).await {
        // Dropping the job drops the child, and `kill_on_drop` kills it.
        Err(_) => {
            tracing::warn!(
                seconds = timeout.as_secs(),
                "bitvavo: lucina-trading timed out and was killed"
            );
            Err(ApiError::new(
                504,
                "bitvavo_timeout",
                "lucina-trading did not answer in time, so the balance was not read",
            ))
        }
        Ok((stdout, stderr, status)) => {
            let status = status.map_err(|_| failed("lucina-trading did not finish"))?;
            Ok((status.code(), stdout, stderr))
        }
    }
}

/// The balance: `lucina-trading`'s own JSON, with the two keys removed from it.
pub async fn run(
    cfg: &BitvavoConfig,
    store: Option<&lucina_secrets::SecretStore>,
) -> Result<Value, ApiError> {
    let Some(bin) = cfg.bin.as_deref() else {
        return Err(unconfigured(
            "LUCINA_TRADING_BIN is not set, so the Bitvavo balance is off",
        ));
    };
    let Some(store) = store else {
        return Err(unconfigured(
            "Lucina secrets is not configured, so the Bitvavo keys cannot be read",
        ));
    };
    let reference = |key: &str| lucina_secrets::SecretRef {
        project: cfg.project.clone(),
        environment: cfg.environment.clone(),
        path: cfg.path.clone(),
        key: key.to_owned(),
    };
    let key = store
        .resolve(&reference(&cfg.key_name), "bitvavo_balance")
        .await
        .map_err(|e| resolve_error(cfg, &cfg.key_name, e))?;
    let secret = store
        .resolve(&reference(&cfg.secret_name), "bitvavo_balance")
        .await
        .map_err(|e| resolve_error(cfg, &cfg.secret_name, e))?;
    let values = [key.expose_secret(), secret.expose_secret()];
    let started = Instant::now();
    let (exit, stdout, stderr) = start(bin, values[0], values[1], cfg.timeout).await?;
    let ms = started.elapsed().as_millis() as u64;
    if exit != Some(0) {
        tracing::warn!(
            exit = exit.unwrap_or(-1),
            ms,
            "bitvavo: lucina-trading failed"
        );
        let mut message = String::from_utf8_lossy(&stderr).into_owned();
        scrub(&mut message, &values);
        let message = clip(&message);
        return Err(failed(if message.is_empty() {
            format!(
                "lucina-trading exited {} and wrote nothing on stderr",
                exit.unwrap_or(-1)
            )
        } else {
            message
        }));
    }
    let mut answer: Value = serde_json::from_slice(&stdout)
        .map_err(|_| failed("lucina-trading answered, but not with JSON"))?;
    scrub_json(&mut answer, &values);
    lucina_secrets::redactor().redact_json(&mut answer);
    tracing::info!(exit = 0, ms, "bitvavo: the balance was read");
    Ok(answer)
}

/// `GET /bitvavo/balance`, on the same auth as `/secrets/run`.
pub async fn balance(st: &crate::AppState) -> Result<Value, ApiError> {
    run(&st.cfg.bitvavo, st.secrets.as_deref()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const KEY_VALUE: &str = "fake-bitvavo-key-0123456789abcdef";
    const SECRET_VALUE: &str = "fake-bitvavo-secret-fedcba9876543210";

    /// The fake `lucina-trading`: it answers with what it was given, and echoes
    /// the key's VALUE so the test can see it taken back out.
    fn fake_trading(dir: &Path, script: &str) -> PathBuf {
        let bin = dir.join("lucina-trading");
        std::fs::write(&bin, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    /// argv, the NAMES of the environment it started with (`/proc/$$/environ`
    /// is what the process was given, before the shell adds its own) and the
    /// value it was handed.
    const ECHO: &str = r#"names=$(tr '\0' '\n' < /proc/$$/environ | sed 's/=.*$//' | sort | tr '\n' ' ')
printf '{"argv":"%s","envnames":"%s","keyvalue":"%s","assets":[{"symbol":"BTC","available":"0.0015","inOrder":"0","eur":62.1}],"total":{"eur":62.1}}' "$*" "$names" "$BITVAVO_API_KEY""#;

    /// `secrets.toml` for a fake Infisical, with the two keys in `lucina / prod /`.
    fn secrets_toml(dir: &Path, infisical: &str) -> PathBuf {
        let creds = dir.join("creds");
        std::fs::create_dir_all(&creds).unwrap();
        std::fs::write(
            creds.join("lucina-infisical-client-id"),
            "fake-machine-identity-id\n",
        )
        .unwrap();
        std::fs::write(
            creds.join("lucina-infisical-client-secret"),
            "fake-machine-identity-secret-77\n",
        )
        .unwrap();
        let file = dir.join("secrets.toml");
        std::fs::write(
            &file,
            format!(
                r#"
[infisical]
url = "{infisical}"
credentials_dir = "{}"

[projects]
lucina = "proj-1"

[scope]
project = "lucina"
environment = "prod"
path = "/"

[audit]
path = "{}"

[redaction]
preload = false
"#,
                creds.display(),
                dir.join("secrets-audit.jsonl").display()
            ),
        )
        .unwrap();
        file
    }

    /// The same store seam the owner-secrets tests use: a fake Infisical, never
    /// the real one. `missing` names the keys it does not have.
    async fn store(
        dir: &Path,
        names: &[&str; 2],
        missing: &[&str],
    ) -> (MockServer, lucina_secrets::SecretStore) {
        let infisical = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/auth/universal-auth/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "accessToken": "fake-infisical-access-token-0123456789",
                "expiresIn": 3600, "accessTokenMaxTTL": 7200, "tokenType": "Bearer"
            })))
            .mount(&infisical)
            .await;
        for (name, value) in [(names[0], KEY_VALUE), (names[1], SECRET_VALUE)] {
            let endpoint = format!("/api/v4/secrets/{name}");
            if missing.contains(&name) {
                Mock::given(method("GET"))
                    .and(path(&endpoint))
                    .respond_with(
                        ResponseTemplate::new(404).set_body_json(json!({"message": "not found"})),
                    )
                    .mount(&infisical)
                    .await;
                continue;
            }
            Mock::given(method("GET"))
                .and(path(&endpoint))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"secret": {
                    "id": "a", "_id": "a", "workspace": "proj-1", "environment": "prod", "version": 3,
                    "type": "shared", "secretKey": name, "secretValue": value, "secretComment": "",
                    "createdAt": "2026-11-01T08:00:00Z", "updatedAt": "2026-12-01T09:00:00Z",
                    "secretValueHidden": false, "secretPath": "/"
                }})))
                .mount(&infisical)
                .await;
        }
        let cfg =
            lucina_secrets::SecretsConfig::load(&secrets_toml(dir, &infisical.uri())).unwrap();
        (
            infisical,
            lucina_secrets::SecretStore::from_config(cfg).unwrap(),
        )
    }

    fn config(bin: PathBuf) -> BitvavoConfig {
        BitvavoConfig {
            bin: Some(bin),
            project: DEFAULT_PROJECT.to_owned(),
            environment: "prod".to_owned(),
            path: "/".to_owned(),
            key_name: DEFAULT_KEY_NAME.to_owned(),
            secret_name: DEFAULT_SECRET_NAME.to_owned(),
            timeout: Duration::from_millis(400),
        }
    }

    fn holds_a_value(what: &str, text: &str) {
        for v in [KEY_VALUE, SECRET_VALUE] {
            assert!(!text.contains(v), "{what} holds a value: {text}");
        }
    }

    #[test]
    fn only_these_six_settings_and_the_defaults() {
        let off = BitvavoConfig::from_lookup(&|_: &str| None);
        assert_eq!(off, BitvavoConfig::default());
        assert!(off.bin.is_none());
        assert_eq!(off.project, "lucina");
        assert_eq!(off.environment, "prod");
        assert_eq!(off.path, "/");
        assert_eq!(off.key_name, "Bitvavo_apikey_ID");
        assert_eq!(off.secret_name, "bitvavo_apikey_secret");
        assert_eq!(off.timeout, TIMEOUT);
        let on = BitvavoConfig::from_lookup(&|k| match k {
            "LUCINA_TRADING_BIN" => Some("/opt/lucina/lucina-trading".into()),
            "LUCINA_BITVAVO_SECRETS_PROJECT" => Some(" trading ".into()),
            "LUCINA_BITVAVO_SECRETS_ENVIRONMENT" => Some("dev".into()),
            "LUCINA_BITVAVO_SECRETS_PATH" => Some("bitvavo/live/".into()),
            "LUCINA_BITVAVO_KEY_NAME" => Some(" Bitvavo.Key-1 ".into()),
            "LUCINA_BITVAVO_SECRET_NAME" => Some("bitvavo_apikey@secret".into()),
            _ => None,
        });
        assert_eq!(
            on.bin.as_deref(),
            Some(Path::new("/opt/lucina/lucina-trading"))
        );
        assert_eq!(on.project, "trading");
        assert_eq!(on.environment, "dev");
        assert_eq!(on.path, "/bitvavo/live");
        assert_eq!(on.key_name, "Bitvavo.Key-1");
        assert_eq!(on.secret_name, "bitvavo_apikey@secret");
        // A relative path and a shape that is not a folder are the feature off, not a surprise.
        let bad = BitvavoConfig::from_lookup(&|k| match k {
            "LUCINA_TRADING_BIN" => Some("lucina-trading".into()),
            "LUCINA_BITVAVO_SECRETS_ENVIRONMENT" => Some("no spaces!".into()),
            "LUCINA_BITVAVO_SECRETS_PATH" => Some("/../etc".into()),
            "LUCINA_BITVAVO_KEY_NAME" => Some("holds spaces!".into()),
            "LUCINA_BITVAVO_SECRET_NAME" => Some(format!("x{}", "y".repeat(256))),
            _ => None,
        });
        assert!(bad.bin.is_none());
        assert_eq!(bad.environment, "prod");
        assert_eq!(bad.path, "/");
        // A name that is not a secret name falls back to the default, and an empty one too.
        assert_eq!(bad.key_name, DEFAULT_KEY_NAME);
        assert_eq!(bad.secret_name, DEFAULT_SECRET_NAME);
        let empty = BitvavoConfig::from_lookup(&|k| {
            (k == "LUCINA_BITVAVO_KEY_NAME").then(|| "   ".to_owned())
        });
        assert_eq!(empty.key_name, DEFAULT_KEY_NAME);
    }

    #[tokio::test]
    async fn the_program_gets_the_fixed_argv_and_only_the_two_keys() {
        let dir = tempfile::tempdir().unwrap();
        let (_server, store) =
            store(dir.path(), &[DEFAULT_KEY_NAME, DEFAULT_SECRET_NAME], &[]).await;
        let cfg = config(fake_trading(dir.path(), ECHO));
        let answer = run(&cfg, Some(&store)).await.unwrap();
        assert_eq!(answer["argv"], "--json bitvavo-balance");
        assert_eq!(
            answer["envnames"].as_str().unwrap().trim_end(),
            "BITVAVO_API_KEY BITVAVO_API_SECRET PATH",
            "nothing but the two keys and a fixed PATH reaches the program"
        );
        assert_eq!(answer["keyvalue"], "[secret]");
        assert_eq!(answer["assets"][0]["symbol"], "BTC");
        holds_a_value("the answer", &answer.to_string());
    }

    /// The names are what the store is asked for; the child still gets the two
    /// env names `lucina-trading` reads.
    #[tokio::test]
    async fn configured_names_are_the_ones_asked_of_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let names = ["team_bitvavo_key", "team_bitvavo_secret"];
        let (_server, store) = store(dir.path(), &names, &[]).await;
        let mut cfg = config(fake_trading(dir.path(), ECHO));
        cfg.key_name = names[0].to_owned();
        cfg.secret_name = names[1].to_owned();
        let answer = run(&cfg, Some(&store)).await.unwrap();
        assert_eq!(answer["keyvalue"], "[secret]");
        assert_eq!(answer["argv"], "--json bitvavo-balance");
        holds_a_value("the answer", &answer.to_string());
    }

    #[tokio::test]
    async fn a_missing_key_names_both_and_points_at_secret_request() {
        let dir = tempfile::tempdir().unwrap();
        let (_server, store) = store(
            dir.path(),
            &[DEFAULT_KEY_NAME, DEFAULT_SECRET_NAME],
            &[DEFAULT_SECRET_NAME],
        )
        .await;
        let cfg = config(fake_trading(dir.path(), ECHO));
        let e = run(&cfg, Some(&store)).await.unwrap_err();
        assert_eq!((e.status.as_u16(), e.code.as_str()), (404, "not_found"));
        for want in [
            DEFAULT_KEY_NAME,
            DEFAULT_SECRET_NAME,
            "lucina / prod /",
            "secret_request",
            "never come to you",
        ] {
            assert!(e.message.contains(want), "{want} missing: {}", e.message);
        }
        holds_a_value("the error", &e.message);
    }

    #[tokio::test]
    async fn a_program_that_takes_too_long_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let (_server, store) =
            store(dir.path(), &[DEFAULT_KEY_NAME, DEFAULT_SECRET_NAME], &[]).await;
        let cfg = config(fake_trading(
            dir.path(),
            "sleep 5\nprintf '{\"assets\":[]}'",
        ));
        let e = run(&cfg, Some(&store)).await.unwrap_err();
        assert_eq!(
            (e.status.as_u16(), e.code.as_str()),
            (504, "bitvavo_timeout")
        );
        holds_a_value("the error", &e.message);
    }

    #[tokio::test]
    async fn a_program_that_fails_answers_with_its_own_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let (_server, store) =
            store(dir.path(), &[DEFAULT_KEY_NAME, DEFAULT_SECRET_NAME], &[]).await;
        let cfg = config(fake_trading(
            dir.path(),
            r#"printf 'bitvavo: rejected the key %s\n' "$BITVAVO_API_KEY" >&2
printf 'junk that is not json at all'
exit 3"#,
        ));
        let e = run(&cfg, Some(&store)).await.unwrap_err();
        assert_eq!(
            (e.status.as_u16(), e.code.as_str()),
            (502, "bitvavo_failed")
        );
        assert!(
            e.message.contains("bitvavo: rejected the key [secret]"),
            "{}",
            e.message
        );
        holds_a_value("the error", &e.message);
    }

    #[tokio::test]
    async fn off_without_the_program_or_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let (_server, store) =
            store(dir.path(), &[DEFAULT_KEY_NAME, DEFAULT_SECRET_NAME], &[]).await;
        let bin = fake_trading(dir.path(), ECHO);
        assert_eq!(unconfigured("").status, 503);
        for (cfg, which) in [
            (BitvavoConfig::default(), "no LUCINA_TRADING_BIN"),
            (
                BitvavoConfig {
                    bin: None,
                    ..config(bin.clone())
                },
                "no LUCINA_TRADING_BIN, the rest set",
            ),
        ] {
            let e = run(&cfg, Some(&store)).await.unwrap_err();
            assert_eq!(
                (e.status.as_u16(), e.code.as_str()),
                (503, "bitvavo_unconfigured"),
                "{which}"
            );
            assert!(!e.message.is_empty(), "{which}");
        }
        let e = run(&config(bin), None).await.unwrap_err();
        assert_eq!(e.status.as_u16(), 503);
        assert!(e.message.contains("Lucina secrets"), "{}", e.message);
    }
}
