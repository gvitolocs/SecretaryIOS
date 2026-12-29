//! Lucina Notebooks (`crates/lucina-notebooks`, `docs/design/notebooks-api.md`) inside the Rust
//! Lucina: `/api/secretary/notebooks/<rest>` goes to the crate's router at `/<rest>` after the
//! Secretary bearer check, and the crate gets Lucina's own pieces:
//!
//! - ingest: web pages and PDF links through the share pipeline's SSRF-safe fetch
//!   (`share::extract`), YouTube through the video pipeline (yt-dlp captions, else local
//!   Whisper; never Gemini or ZCode for a notebook), audio and video files through Whisper,
//!   Office files and OCR from `share::extract`, files on Lucina's computer (copied from
//!   the container with `docker cp`, or over ssh from another computer of hers);
//! - models: the local Qwen gateway, which is where a notebook's documents stay unless
//!   `LUCINA_NOTEBOOKS_MODEL` names a route off this machine (`primary_client`, TC-C038 finding 1); the
//!   model her turns run on is such a route, and is reached only by that setting;
//! - embeddings: `lucina-notebooks-embed.service` (EmbeddingGemma 2 on the CPU, :8897);
//! - notes: secretary-server's Keep store (`LUCINA_SECRETARY_SERVER_URL`, service token);
//! - speech: kokoro (:18880).
//!
//! Env: `LUCINA_NOTEBOOKS` (`off` disables), `LUCINA_NOTEBOOKS_DIR` (default
//! `<data dir>/notebooks`), `LUCINA_NOTEBOOKS_EMBED_URL`, `LUCINA_NOTEBOOKS_TTS_URL`,
//! `LUCINA_NOTEBOOKS_QWEN_URL`, `LUCINA_NOTEBOOKS_QWEN_MODEL`, `LUCINA_NOTEBOOKS_QWEN_KEY_FILE`,
//! `LUCINA_NOTEBOOKS_SANDBOX` (container, default `lucina-workspace`), and for a computer of
//! hers that is not a container (`Computer` below): `LUCINA_NOTEBOOKS_SSH` (`user@host`, such
//! as `tetris@tetris` for her desktop on the phone) and `LUCINA_NOTEBOOKS_HOME` (her home
//! there, default `/home/cua/`). `LUCINA_NOTEBOOKS_MODEL` is the one setting that sends a
//! notebook's documents off this machine, and only these words do: `turn`, `free`, `qoder`,
//! `mistral`, `deepseek`, `paid` (`keeps_documents_local`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, Uri};
use axum::response::{IntoResponse, Response};
use lucina_llm::{DeepSeek, DeepSeekConfig, KeySource};
use lucina_notebooks::chunk::Part;
use lucina_notebooks::embed::HttpEmbedder;
use lucina_notebooks::ingest::{self, Extracted, Extractor};
use lucina_notebooks::keep::HttpKeep;
use lucina_notebooks::llm::Clients;
use lucina_notebooks::podcast::Kokoro;
use lucina_notebooks::{Config as NbConfig, Deps, Notebooks};
use tower::ServiceExt;

use crate::AppState;

const PREFIX: &str = "/api/secretary/notebooks";
const SANDBOX_MAX: u64 = 200 * 1024 * 1024;

static NOTEBOOKS: OnceLock<Option<Notebooks>> = OnceLock::new();

fn env(k: &str) -> Option<String> {
    std::env::var(k)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// The gateway's address when the owner has not named one: this machine, where the model runs under the
/// GPU lease (`docs/local-models.md`).
const QWEN_URL: &str = "http://127.0.0.1:11436/v1";

/// The local Qwen gateway's bearer: the file `LUCINA_NOTEBOOKS_QWEN_KEY_FILE` names, or
/// `QWEN_OPENAI_API_KEY` in `~/.config/qwen-openai.env` under `home`.
///
/// Whether a gateway is *there* is not this question, and never was: the usual shape of one (`llama-server`,
/// `ollama`) has no key at all, so a missing file says nothing about the model on this machine. What a key says
/// is whether the gateway will take the call once it is made (TC-C038, finding 1).
fn qwen_key_on(look: &dyn Fn(&str) -> Option<String>, home: Option<&Path>) -> Option<String> {
    if let Some(f) = look("LUCINA_NOTEBOOKS_QWEN_KEY_FILE") {
        return std::fs::read_to_string(f).ok().map(|s| s.trim().to_owned());
    }
    let home = home?;
    let text = std::fs::read_to_string(home.join(".config/qwen-openai.env")).ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("QWEN_OPENAI_API_KEY="))
        .map(|v| v.trim().trim_matches('"').to_owned())
        .filter(|v| !v.is_empty())
}

/// The local gateway as a model, from the owner's settings: its address, its name, and its key when he has
/// one. A function of a lookup and not of the process environment so a test can stand a gateway of its own at
/// the address (`Computer::from_lookup` below is the same shape), and a keyless gateway is built exactly like a
/// keyed one.
fn local_client_on(
    look: &dyn Fn(&str) -> Option<String>,
    home: Option<&Path>,
) -> Option<Arc<dyn lucina_llm::ChatModel>> {
    let gateway = DeepSeek::new(DeepSeekConfig {
        base_url: look("LUCINA_NOTEBOOKS_QWEN_URL").unwrap_or_else(|| QWEN_URL.into()),
        model: look("LUCINA_NOTEBOOKS_QWEN_MODEL").unwrap_or_else(|| "qwen3.8:27b-128k".into()),
        key: match qwen_key_on(look, home) {
            Some(k) => KeySource::Inline(k),
            None => KeySource::None,
        },
        // A cold start loads the model first.
        timeout: Duration::from_secs(600),
        ..DeepSeekConfig::default()
    })
    // The gateway is asked whether or not the owner wrote a key down: an endpoint on this machine usually
    // takes none, so a key file cannot be what decides whether the model is there (finding 1).
    .map(lucina_llm::DeepSeek::key_optional)
    .ok()?;
    Some(Arc::new(LocalOnly {
        gateway: Arc::new(gateway),
    }))
}

/// The gateway of this machine's own settings.
fn local_client() -> Option<Arc<dyn lucina_llm::ChatModel>> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    local_client_on(&env, home.as_deref())
}

/// A model that is only ever this machine: the gateway's own failure to answer becomes the sentence, because
/// "could not connect to 127.0.0.1:11436" is not what the owner needs to read to learn that his notebook did
/// not run (TC-C038, finding 1).
struct LocalOnly {
    gateway: Arc<dyn lucina_llm::ChatModel>,
}

#[async_trait::async_trait]
impl lucina_llm::ChatModel for LocalOnly {
    async fn complete(
        &self,
        request: lucina_llm::ChatRequest,
    ) -> Result<lucina_llm::ChatResponse, lucina_llm::LlmError> {
        self.gateway.complete(request).await.map_err(|e| match e {
            lucina_llm::LlmError::Transport(_) | lucina_llm::LlmError::Timeout => {
                lucina_llm::LlmError::NoLocalModel
            }
            other => other,
        })
    }
}

/// Which route the owner asked his notebooks to take (`LUCINA_NOTEBOOKS_MODEL`, TC-C038 finding 1): the
/// documents stay on this machine unless the setting *names* a route off it, so the default of nothing set is
/// the local gateway and not the model her turns run on. The names it accepts for leaving are the routes this
/// server holds: `turn`, `free` and `qoder` for the chain the turns use, and `deepseek` for the paid host —
/// which that chain reaches only when `LUCINA_MODEL_PROVIDER` put it there. A word that is none of these keeps
/// the notebook on the machine: a typo is not permission to send his documents out.
pub(crate) fn keeps_documents_local(want: Option<&str>) -> bool {
    !matches!(
        want.map(str::trim)
            .filter(|w| !w.is_empty())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("turn" | "free" | "qoder" | "mistral" | "deepseek" | "paid")
    )
}

/// The model a notebook's own calls run on — an ask, a transformation, a podcast script, and the source words
/// that arrive already written (TC-C038, finding 1): the local gateway, which is where they stay, unless
/// `LUCINA_NOTEBOOKS_MODEL` names a route off this machine. Reading a source that has no words of its own is the
/// extractor's work, and `build` hands it this same client: a read that has to ask a model asks the notebook's,
/// never the one her turns run on.
///
/// This is not about money, whatever the cost of the answer is. The free lane was picked for a notebook because
/// it spends no credits, and it carries no promise about how long a service keeps the text it was sent
/// (`docs/design/message-delete.md` has that as UNKNOWN); what a notebook sends to a model is the owner's own
/// text, so the default is the model on his machine and the paid one is only what
/// `LUCINA_MODEL_PROVIDER` named. With a setting that asks for a cloud route her turns' model answers, which is
/// what the owner asked for and says so in the same words as a turn.
///
/// `want` is that setting and `local` the gateway, which `build` reads and a test hands directly. Nobody at that
/// address takes the failure personally: the call says the local model is not available, and no cloud route is
/// reached for want of a gateway — that fallback is the whole thing this finding is about.
pub(crate) fn primary_client(
    st: &AppState,
    want: Option<&str>,
    local: Option<Arc<dyn lucina_llm::ChatModel>>,
) -> Arc<dyn lucina_llm::ChatModel> {
    if keeps_documents_local(want) {
        return local.unwrap_or_else(|| Arc::new(NothingHere));
    }
    st.model.clone()
}

/// The setting asked for the machine and there is no client for it at all — an address too broken to build.
/// Failing here is the promise; falling through to a cloud model would be the finding.
struct NothingHere;

#[async_trait::async_trait]
impl lucina_llm::ChatModel for NothingHere {
    async fn complete(
        &self,
        _: lucina_llm::ChatRequest,
    ) -> Result<lucina_llm::ChatResponse, lucina_llm::LlmError> {
        Err(lucina_llm::LlmError::NoLocalModel)
    }
}

fn build(st: &AppState) -> anyhow::Result<Option<Notebooks>> {
    if env("LUCINA_NOTEBOOKS").as_deref() == Some("off") {
        return Ok(None);
    }
    let dir = env("LUCINA_NOTEBOOKS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| st.cfg.data_dir.join("notebooks"));
    let mut cfg = NbConfig::new(dir);
    cfg.ffmpeg = st.cfg.video.ffmpeg.clone();
    let qwen: Option<Arc<dyn lucina_llm::ChatModel>> = local_client();
    // The route once, for both halves of the pipeline: the model a notebook asks, and the model its reading
    // asks. They are the same client because they answer the same question, and a source that arrives without
    // words is not a licence to reach her turns' model (TC-C038, finding 1).
    let primary = primary_client(st, env("LUCINA_NOTEBOOKS_MODEL").as_deref(), qwen.clone());
    let keep_url =
        env("LUCINA_SECRETARY_SERVER_URL").unwrap_or_else(|| "https://getsecretary.tech".into());
    let keep_token = env("LUCINA_SECRETARY_SERVICE_TOKEN_FILE").unwrap_or_default();
    let deps = Deps {
        extractor: Arc::new(LucinaExtractor {
            st: st.clone(),
            model: primary.clone(),
        }),
        // The embedding service is not part of this question: a notebook searches by word without
        // it, which is how `ask` finds its passages (`lucina_notebooks::search`).
        embedder: Some(Arc::new(HttpEmbedder::new(
            env("LUCINA_NOTEBOOKS_EMBED_URL")
                .unwrap_or_else(|| "http://127.0.0.1:8897/v1/embeddings".into()),
            "embeddinggemma-2",
        ))),
        llm: Arc::new(Clients { primary, qwen }),
        keep: Arc::new(HttpKeep::new(keep_url, keep_token)),
        tts: Arc::new(Kokoro::new(
            env("LUCINA_NOTEBOOKS_TTS_URL").unwrap_or_else(|| "http://127.0.0.1:18880".into()),
        )),
    };
    Ok(Some(Notebooks::open(cfg, deps)?))
}

fn get(st: &AppState) -> Option<&'static Notebooks> {
    NOTEBOOKS
        .get_or_init(|| match build(st) {
            Ok(n) => n,
            Err(e) => {
                tracing::error!(error = %e, "notebooks: could not start");
                None
            }
        })
        .as_ref()
}

/// At startup: open the store and start the workers (they resume unfinished work).
pub fn start(st: &AppState) {
    if let Some(nb) = get(st) {
        nb.start();
        tracing::info!("notebooks: ready");
    }
}

/// `/api/secretary/notebooks/<rest>` → the crate's router.
pub async fn route(
    st: &AppState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    let Some(nb) = get(st) else {
        return crate::api::ApiError::new(503, "unavailable", "Notebooks are not available")
            .into_response();
    };
    let rest = uri.path().strip_prefix(PREFIX).unwrap_or("");
    let path = if rest.is_empty() { "/" } else { rest };
    let pq = match uri.query() {
        Some(q) => format!("{path}?{q}"),
        None => path.to_owned(),
    };
    let mut req = Request::builder().method(method.clone()).uri(pq);
    for (k, v) in headers {
        if k != axum::http::header::AUTHORIZATION && k != axum::http::header::COOKIE {
            req = req.header(k, v);
        }
    }
    let Ok(req) = req.body(body) else {
        return crate::api::ApiError::new(400, "bad_request", "bad path").into_response();
    };
    match lucina_notebooks::api::router(nb.clone()).oneshot(req).await {
        Ok(r) => r,
        Err(never) => match never {},
    }
}

struct LucinaExtractor {
    st: AppState,
    /// The model this notebook may ask when a source has no words of its own: the notebook's own route, which
    /// is this machine unless `LUCINA_NOTEBOOKS_MODEL` named one off it — never the model her turns run on
    /// (TC-C038, finding 1).
    model: Arc<dyn lucina_llm::ChatModel>,
}

const AV_EXT: [&str; 12] = [
    "mp3", "m4a", "wav", "ogg", "opus", "flac", "aac", "mp4", "mkv", "mov", "webm", "m4v",
];
const OFFICE_EXT: [&str; 7] = ["docx", "pptx", "xlsx", "odt", "odp", "ods", "epub"];
const IMAGE_EXT: [&str; 5] = ["png", "jpg", "jpeg", "webp", "tiff"];

impl LucinaExtractor {
    async fn youtube(&self, url: &str, work: &Path) -> anyhow::Result<Extracted> {
        let cfg = &self.st.cfg.video;
        let meta = crate::video::fetch::metadata(cfg, url).await?;
        if meta.duration > cfg.max_duration.as_secs_f64() {
            anyhow::bail!(
                "the video is longer than {} minutes",
                cfg.max_duration.as_secs() / 60
            );
        }
        let files = crate::video::fetch::download(cfg, url, &meta, work).await?;
        let mut segs = Vec::new();
        if let Some(vtt) = &files.subtitles {
            segs = crate::video::transcript::parse_vtt(
                &tokio::fs::read_to_string(vtt).await.unwrap_or_default(),
            );
        }
        if segs.iter().map(|s| s.text.len()).sum::<usize>() < 200 {
            segs = crate::video::transcript::whisper(cfg, &meta, &files.video, work)
                .await?
                .segments;
        }
        let mut parts = vec![Part {
            text: format!(
                "{}\n{}\n\n{}",
                meta.title,
                meta.channel,
                meta.description.chars().take(3000).collect::<String>()
            ),
            ..Default::default()
        }];
        parts.extend(segs.into_iter().map(|s| Part {
            text: s.text,
            page: None,
            start_s: Some(s.start),
        }));
        let _ = tokio::fs::remove_file(&files.video).await;
        Ok(Extracted {
            title: Some(meta.title.clone()),
            kind: Some("youtube".into()),
            parts,
            duration_s: Some(meta.duration),
            ..Default::default()
        })
    }

    async fn whisper(&self, path: &Path, work: &Path) -> anyhow::Result<Extracted> {
        let cfg = &self.st.cfg.video;
        let wav = work.join("audio.wav");
        let out = tokio::process::Command::new("nice")
            .args(["-n", "10"])
            .arg(&cfg.ffmpeg)
            .args(["-nostdin", "-v", "error", "-y", "-i"])
            .arg(path)
            .args(["-vn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
            .arg(&wav)
            .kill_on_drop(true)
            .output()
            .await?;
        if !out.status.success() {
            anyhow::bail!("ffmpeg could not read the audio");
        }
        let secs = tokio::fs::metadata(&wav).await?.len() as f64 / 32_000.0;
        let dir = work.join("whisper");
        tokio::fs::create_dir_all(&dir).await?;
        let t = lucina_memo::transcribe::transcribe_prompted(
            &cfg.whisper,
            &wav,
            &dir,
            secs,
            cfg.whisper.gpu_wait,
            "",
        )
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        let _ = tokio::fs::remove_file(&wav).await;
        Ok(Extracted {
            kind: Some("audio".into()),
            parts: t
                .segments
                .into_iter()
                .map(|s| Part {
                    text: s.text.trim().to_owned(),
                    page: None,
                    start_s: Some(s.start),
                })
                .filter(|p| !p.text.is_empty())
                .collect(),
            duration_s: Some(secs),
            ..Default::default()
        })
    }
}

#[async_trait::async_trait]
impl Extractor for LucinaExtractor {
    async fn url(&self, url: &str, work: &Path) -> anyhow::Result<Extracted> {
        if ingest::youtube_id(url).is_some() {
            return self.youtube(url, work).await;
        }
        let (bytes, mime) = crate::share::extract::download(&self.st, url).await?;
        if mime.starts_with("application/pdf") || bytes.starts_with(b"%PDF") {
            let name = url
                .rsplit('/')
                .next()
                .filter(|n| n.to_ascii_lowercase().ends_with(".pdf"))
                .map(|n| n.split('?').next().unwrap_or(n).to_owned())
                .unwrap_or_else(|| "document.pdf".into());
            let path = work.join(&name);
            tokio::fs::write(&path, &bytes).await?;
            let mut x = self.file(&path, &name, work).await?;
            x.file = Some(path);
            return Ok(x);
        }
        let (title, text) = crate::share::extract::html_text(&String::from_utf8_lossy(&bytes));
        Ok(Extracted {
            title: Some(title).filter(|t| !t.is_empty()),
            kind: Some("web".into()),
            parts: vec![Part {
                text,
                ..Default::default()
            }],
            ..Default::default()
        })
    }

    async fn file(&self, path: &Path, name: &str, work: &Path) -> anyhow::Result<Extracted> {
        if let Some(mut x) = ingest::basic_file(path, name).await? {
            // A scanned PDF has no text layer: OCR what the share pipeline can. The look at the page is this
            // machine's own — the share's picture endpoint is the owner's setting for shares, and a notebook
            // was never given that route (TC-C038, finding 2).
            if x.kind.as_deref() == Some("pdf") && x.text().chars().count() < 200 {
                let ocr = crate::share::extract::pdf(
                    &self.st,
                    path,
                    "",
                    false,
                    self.model.as_ref(),
                    crate::share::vision::Route::ThisMachine,
                )
                .await?;
                if ocr.text.trim().chars().count() > x.text().chars().count() {
                    x.parts = vec![Part {
                        text: ocr.text,
                        page: Some(1),
                        start_s: None,
                    }];
                }
            }
            return Ok(x);
        }
        let ext = ingest::extension(name);
        if AV_EXT.contains(&ext.as_str()) {
            return self.whisper(path, work).await;
        }
        if OFFICE_EXT.contains(&ext.as_str()) {
            let p = path.to_owned();
            let text =
                tokio::task::spawn_blocking(move || crate::share::extract::document(&p)).await??;
            return Ok(Extracted {
                kind: Some("file".into()),
                parts: vec![Part {
                    text,
                    ..Default::default()
                }],
                ..Default::default()
            });
        }
        if IMAGE_EXT.contains(&ext.as_str()) {
            let text = crate::share::extract::ocr(path).await?;
            return Ok(Extracted {
                kind: Some("file".into()),
                parts: vec![Part {
                    text,
                    ..Default::default()
                }],
                ..Default::default()
            });
        }
        anyhow::bail!("Notebooks can't read .{ext} files yet")
    }

    async fn sandbox(&self, path: &str, dest_dir: &Path) -> anyhow::Result<PathBuf> {
        let computer = Computer::from_env()?;
        if !computer.holds(path) {
            anyhow::bail!("only files under {} on Lucina's computer", computer.home());
        }
        let size = computer.stat(path).kill_on_drop(true).output().await?;
        let info = String::from_utf8_lossy(&size.stdout).trim().to_owned();
        let (bytes, kind) = info.split_once(' ').unwrap_or(("", ""));
        if !size.status.success() || kind != "regular file" {
            anyhow::bail!("no such file on Lucina's computer: {path}");
        }
        if bytes.parse::<u64>().unwrap_or(u64::MAX) > SANDBOX_MAX {
            anyhow::bail!("the file is larger than 200 MB");
        }
        tokio::fs::create_dir_all(dest_dir).await?;
        let name = path.rsplit('/').next().unwrap_or("file");
        let dest = dest_dir.join(name);
        let out = tokio::time::timeout(
            Duration::from_secs(300),
            computer.copy(path, &dest)?.output(),
        )
        .await??;
        if !out.status.success() {
            anyhow::bail!(
                "copying from Lucina's computer failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(dest)
    }
}

/// Lucina's computer as notebooks reach it: the container, with `docker` (the default:
/// `LUCINA_NOTEBOOKS_SANDBOX`), or another computer of hers over ssh
/// (`LUCINA_NOTEBOOKS_SSH`, `user@host`, with this server's own key and known hosts).
/// Files come only from under her home there (`LUCINA_NOTEBOOKS_HOME`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Computer {
    Container(String),
    Ssh { host: String, home: String },
}

/// The server's own key or nothing: no password prompt, and an unknown host key is refused.
const SSH: [&str; 6] = [
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=10",
    "-o",
    "StrictHostKeyChecking=yes",
];

/// Quoted for the shell at the other end: single quotes, with nothing else interpreted.
fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

impl Computer {
    fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(env)
    }

    fn from_lookup(look: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let look = |k: &str| look(k).filter(|v| !v.trim().is_empty());
        let Some(host) = look("LUCINA_NOTEBOOKS_SSH") else {
            return Ok(Self::Container(
                look("LUCINA_NOTEBOOKS_SANDBOX").unwrap_or_else(|| "lucina-workspace".into()),
            ));
        };
        // A destination, never an option of ssh: one word of user, host, dot, dash.
        if host.starts_with('-')
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "@.-_".contains(c))
        {
            anyhow::bail!("LUCINA_NOTEBOOKS_SSH must be `user@host`, not {host:?}");
        }
        let home = look("LUCINA_NOTEBOOKS_HOME").unwrap_or_else(|| "/home/cua/".into());
        let home = if home.ends_with('/') {
            home
        } else {
            format!("{home}/")
        };
        Ok(Self::Ssh { host, home })
    }

    /// Her home folder on that computer, with its closing slash.
    fn home(&self) -> &str {
        match self {
            Self::Container(_) => "/home/cua/",
            Self::Ssh { home, .. } => home,
        }
    }

    /// A path under her home, with no `..`: the only files that may leave her computer.
    fn holds(&self, path: &str) -> bool {
        path.starts_with(self.home()) && !path.split('/').any(|p| p == "..")
    }

    /// `stat -c "%s %F"` of the file there: its size and its kind.
    fn stat(&self, path: &str) -> tokio::process::Command {
        match self {
            Self::Container(c) => {
                let mut cmd = tokio::process::Command::new("docker");
                cmd.args(["exec", c.as_str(), "stat", "-c", "%s %F", path]);
                cmd
            }
            Self::Ssh { host, .. } => {
                let mut cmd = tokio::process::Command::new("ssh");
                cmd.args(SSH)
                    .arg(host)
                    .arg(format!("stat -c '%s %F' -- {}", quoted(path)));
                cmd
            }
        }
    }

    /// The command that copies the file there into `dest`.
    fn copy(&self, path: &str, dest: &Path) -> std::io::Result<tokio::process::Command> {
        match self {
            Self::Container(c) => {
                let mut cmd = tokio::process::Command::new("docker");
                cmd.arg("cp").arg(format!("{c}:{path}")).arg(dest);
                Ok(cmd)
            }
            Self::Ssh { host, .. } => {
                let mut cmd = tokio::process::Command::new("ssh");
                cmd.args(SSH)
                    .arg(host)
                    .arg(format!("cat -- {}", quoted(path)));
                cmd.stdout(std::fs::File::create(dest)?);
                Ok(cmd)
            }
        }
    }
}

#[cfg(test)]
mod computer_tests {
    use super::*;

    #[test]
    fn her_container_is_the_default_and_its_home_is_cua_s() {
        let c = Computer::from_lookup(|k| {
            (k == "LUCINA_NOTEBOOKS_SANDBOX").then(|| "other-box".into())
        })
        .unwrap();
        assert_eq!(c, Computer::Container("other-box".into()));
        assert_eq!(c.home(), "/home/cua/");
        assert_eq!(
            Computer::from_lookup(|_| None).unwrap(),
            Computer::Container("lucina-workspace".into())
        );
        assert!(c.holds("/home/cua/Documents/notes.pdf"));
        for p in [
            "/etc/passwd",
            "/home/cua/../nez/.ssh/id_ed25519",
            "/home/cuax/file",
            "home/cua/file",
        ] {
            assert!(!c.holds(p), "{p}");
        }
    }

    #[test]
    fn another_computer_of_hers_is_reached_by_ssh_under_its_own_home() {
        let c = Computer::from_lookup(|k| match k {
            "LUCINA_NOTEBOOKS_SSH" => Some("tetris@tetris".into()),
            "LUCINA_NOTEBOOKS_HOME" => Some("/home/tetris".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(
            c,
            Computer::Ssh {
                host: "tetris@tetris".into(),
                home: "/home/tetris/".into()
            }
        );
        assert!(c.holds("/home/tetris/Documents/notes.pdf"));
        // The container's home is not hers there.
        assert!(!c.holds("/home/cua/Documents/notes.pdf"));
        assert!(!c.holds("/home/tetrisx/file"));
        // The container named in the environment is not consulted once ssh is named.
        let c = Computer::from_lookup(|k| match k {
            "LUCINA_NOTEBOOKS_SSH" => Some("u@h".into()),
            "LUCINA_NOTEBOOKS_SANDBOX" => Some("other-box".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(c.home(), "/home/cua/");
    }

    #[test]
    fn a_destination_that_is_not_user_at_host_is_refused() {
        for bad in ["-oProxyCommand=evil", "a b", "u@h;rm", "u@h/x"] {
            assert!(
                Computer::from_lookup(|k| (k == "LUCINA_NOTEBOOKS_SSH").then(|| bad.into()))
                    .is_err(),
                "{bad:?}"
            );
        }
        // A blank value is "not set": the container stays.
        assert_eq!(
            Computer::from_lookup(|_| Some("  ".into())).unwrap(),
            Computer::Container("lucina-workspace".into())
        );
    }

    #[test]
    fn the_path_is_one_quoted_word_for_the_remote_shell() {
        assert_eq!(
            quoted("/home/tetris/my notes.pdf"),
            "'/home/tetris/my notes.pdf'"
        );
        assert_eq!(quoted("it's"), "'it'\\''s'");
        assert_eq!(quoted("a;rm -rf ~"), "'a;rm -rf ~'");
        let c =
            Computer::from_lookup(|k| (k == "LUCINA_NOTEBOOKS_SSH").then(|| "u@h".into())).unwrap();
        let said: Vec<String> = c
            .stat("it's")
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(said.last().unwrap(), "stat -c '%s %F' -- 'it'\\''s'");
        // The container route passes the path as it is: no shell reads it.
        let d = Computer::Container("box".into());
        let said: Vec<String> = d
            .stat("it's")
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            said,
            ["exec", "box", "stat", "-c", "%s %F", "it's"].map(String::from)
        );
    }
}

/// Where a notebook's documents go (TC-C038, finding 1). These tests run the pipeline itself — a document
/// ingested and a question asked, through the crate's own router — against fake servers standing for each
/// route, and read which of them was reached. The property is about where the owner's bytes go, not about
/// what an answer costs.
#[cfg(test)]
mod route_tests {
    use super::*;
    use crate::config::Config;
    use axum::http::{Request, StatusCode};
    use lucina_notebooks::keep::HttpKeep;
    use lucina_notebooks::podcast::Kokoro;
    use lucina_notebooks::{Config as NbConfig, Deps, Notebooks};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    /// A model that answers every request with words of its own: the answer names the route that reached it,
    /// and its `requests` are the witness that a call was made.
    async fn server(words: &str) -> crate::fake::Fake {
        let script: crate::fake::Script =
            serde_json::from_value(json!({ "default": { "content": words } })).unwrap();
        crate::fake::spawn("127.0.0.1:0".parse().unwrap(), script, None)
            .await
            .unwrap()
    }

    /// [`server`], reporting `name` for itself: the name an endpoint says about itself is what a reply is
    /// labelled with, so a test can read which route answered (TC-C038, round 6, finding 5).
    async fn named_server(words: &str, name: &str) -> crate::fake::Fake {
        let script: crate::fake::Script = serde_json::from_value(json!({
            "default": { "content": words, "model": name }
        }))
        .unwrap();
        crate::fake::spawn("127.0.0.1:0".parse().unwrap(), script, None)
            .await
            .unwrap()
    }

    /// [`server`], holding its answer back for `delay_ms` milliseconds: a picture model that is up and never
    /// gets to the line within the read's budget (TC-C038, round 6, finding 3).
    async fn slow_server(words: &str, delay_ms: u64) -> crate::fake::Fake {
        let script: crate::fake::Script = serde_json::from_value(json!({
            "default": { "content": words, "delayMs": delay_ms }
        }))
        .unwrap();
        crate::fake::spawn("127.0.0.1:0".parse().unwrap(), script, None)
            .await
            .unwrap()
    }

    /// The free `qodercli`, noting in `log` every time it was run. A notebook that reached it reached a
    /// service whose retention the repo marks UNKNOWN, which is the thing finding 1 refuses.
    fn watched_cli(dir: &Path, log: &Path) -> PathBuf {
        let bin = dir.join("qodercli");
        crate::fake::write_exec(
            &bin,
            &r#"#!/bin/sh
cat >/dev/null
echo asked >> '@LOG@'
printf '{"result":"the free chain answered","is_error":false,"total_credits":0}'
"#
            .replace("@LOG@", &log.display().to_string()),
        );
        bin
    }

    /// A machine with every route configured and no route chosen: the free chain her turns run on, Mistral,
    /// and the paid host, each with its own fake.
    fn state(dir: &Path, cli: &Path, mistral: &str, paid: &str) -> AppState {
        state_on(dir, cli, mistral, paid, None)
    }

    /// [`state`], with the owner's picture endpoint for *shares* (`LUCINA_VISION_URL`) written down as
    /// `share_vision`: the route a notebook's own pages are never read through (TC-C038, finding 2).
    fn state_on(
        dir: &Path,
        cli: &Path,
        mistral: &str,
        paid: &str,
        share_vision: Option<&str>,
    ) -> AppState {
        AppState::build(config_of(dir, cli, mistral, paid, share_vision), None).unwrap()
    }

    /// Every route configured and none chosen, as the owner's settings would hold it. `share_vision` is
    /// `LUCINA_VISION_URL`, the picture endpoint of the *shares*.
    fn config_of(
        dir: &Path,
        cli: &Path,
        mistral: &str,
        paid: &str,
        share_vision: Option<&str>,
    ) -> Config {
        let mut cfg = Config::for_data_dir(dir);
        cfg.share.vision_url = share_vision.map(str::to_owned);
        cfg.qoder.enabled = true;
        cfg.qoder.bin = cli.to_path_buf();
        cfg.qoder.cwd = dir.to_path_buf();
        for field in [&mut cfg.mistral, &mut cfg.raffy] {
            *field = DeepSeekConfig {
                base_url: mistral.to_owned(),
                key: KeySource::Inline("test-key".into()),
                max_retries: 0,
                ..DeepSeekConfig::default()
            };
        }
        cfg.deepseek = DeepSeekConfig {
            base_url: paid.to_owned(),
            key: KeySource::Inline("test-key".into()),
            max_retries: 0,
            ..DeepSeekConfig::default()
        };
        cfg
    }

    /// The pipeline open on a folder of its own, with the models the server hands it.
    fn pipeline(st: &AppState, clients: Clients) -> Notebooks {
        let dir = st.cfg.data_dir.join("nb");
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = NbConfig::new(dir.clone());
        cfg.ffmpeg = st.cfg.video.ffmpeg.clone();
        for d in ["files", "podcasts", "work"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        Notebooks::open(
            cfg,
            Deps {
                extractor: Arc::new(LucinaExtractor {
                    st: st.clone(),
                    model: clients.primary.clone(),
                }),
                // The embedding service is not part of this question: a notebook searches by word without
                // it, which is how `ask` finds its passages (`lucina_notebooks::search`).
                embedder: None,
                llm: Arc::new(clients),
                keep: Arc::new(HttpKeep::new("http://127.0.0.1:1", "")),
                tts: Arc::new(Kokoro::new("http://127.0.0.1:1")),
            },
        )
        .unwrap()
    }

    async fn call(
        nb: &Notebooks,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        let body = match body {
            Some(v) => {
                req = req.header(axum::http::header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let resp = lucina_notebooks::api::router(nb.clone())
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// A document in and a question asked, with the ids the store has for them and the status the answer
    /// came back with — which is the thing two of these tests read.
    async fn ingest_and_ask(nb: &Notebooks) -> (String, StatusCode, Value) {
        let (_, v) = call(nb, "POST", "/", Some(json!({ "name": "papers" }))).await;
        let id = v["id"].as_str().unwrap().to_owned();
        let (s, v) = call(
            nb,
            "POST",
            &format!("/{id}/sources"),
            Some(json!({
                "kind": "text",
                "title": "passport",
                "text": "Passport scan of the owner. Document number E1234567. Date of birth 1980-03-01, \
                         issued by the state, valid to 2031. The machine-readable line repeats the number \
                         and the surname."
            })),
        )
        .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{v}");
        let src = v["id"].as_str().unwrap().to_owned();
        nb.drain().await;
        let (s, chat) = call(nb, "POST", &format!("/{id}/chats"), Some(json!({}))).await;
        assert_eq!(s, StatusCode::CREATED, "{chat}");
        let c = chat["id"].as_str().unwrap().to_owned();
        let (s, reply) = call(
            nb,
            "POST",
            &format!("/chats/{c}/messages"),
            Some(json!({ "text": "what number is on this document?" })),
        )
        .await;
        (src, s, reply)
    }

    /// A chat of its own and one message sent with the model word a client carries — the request the apps
    /// already installed on a phone send, whose default is the word `deepseek`.
    async fn ask_with_word(nb: &Notebooks, word: &str) -> (StatusCode, Value) {
        let (_, v) = call(nb, "POST", "/", Some(json!({ "name": "papers" }))).await;
        let id = v["id"].as_str().unwrap().to_owned();
        let (_, chat) = call(nb, "POST", &format!("/{id}/chats"), Some(json!({}))).await;
        let c = chat["id"].as_str().unwrap().to_owned();
        call(
            nb,
            "POST",
            &format!("/chats/{c}/messages"),
            Some(json!({ "text": "what is in here?", "model": word })),
        )
        .await
    }

    /// Nothing set: the local gateway answers the ingest of a text source and the ask, and the routes off this
    /// machine — the chain her turns run on, Mistral, the paid host — are not reached at all (TC-C038, finding 1).
    /// A source that has to be *read* is the same property and its own test,
    /// `a_notebook_that_has_to_be_read_is_read_on_this_machine`.
    #[tokio::test]
    async fn a_notebook_of_its_own_stays_on_this_machine() {
        let dir = tempfile::tempdir().unwrap();
        let local = server("the local gateway answered").await;
        let mistral = server("mistral answered").await;
        let paid = server("the paid host answered").await;
        let log = dir.path().join("qoder-was-run");
        let st = state(
            dir.path(),
            &watched_cli(dir.path(), &log),
            &mistral.base_url,
            &paid.base_url,
        );
        let gateway = local_client_on(
            &|k| (k == "LUCINA_NOTEBOOKS_QWEN_URL").then(|| local.base_url.clone()),
            None,
        );
        let nb = pipeline(
            &st,
            Clients {
                primary: primary_client(&st, None, gateway.clone()),
                qwen: gateway,
            },
        );

        let (src, s, reply) = ingest_and_ask(&nb).await;
        assert_eq!(s, StatusCode::OK, "a notebook could not be asked: {reply}");
        assert!(
            reply["reply"]["text"]
                .as_str()
                .unwrap_or_default()
                .contains("the local gateway answered"),
            "a notebook did not run on its own machine: {reply}"
        );
        let (_, source) = call(&nb, "GET", &format!("/sources/{src}"), None).await;
        assert_eq!(
            source["status"], "ready",
            "the ingest did not run: {source}"
        );

        assert!(
            !local.requests().is_empty(),
            "the local gateway was never asked"
        );
        assert!(mistral.requests().is_empty(), "a notebook reached Mistral");
        assert!(
            paid.requests().is_empty(),
            "a notebook reached the paid host"
        );
        assert!(
            !log.exists(),
            "a notebook ran the free CLI, which is a route off this machine"
        );
    }

    /// The gateway is not there: everything a notebook asks it for fails with the sentence about the local
    /// model — the transformation of the source and the question both — and nothing else at all is called.
    /// A notebook does not go looking for a cloud route for want of a local one (TC-C038, finding 1).
    #[tokio::test]
    async fn a_notebook_without_its_gateway_says_so_and_reaches_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        // A gateway that is not running: an address nothing here can listen on, which is the shape of a
        // machine whose model service is stopped. Port 1 rather than an ephemeral one "free a moment
        // ago": the lib suite starts hundreds of mock servers, and one of them can take that number
        // back before this read runs, so the dead gateway answers with another test's reply.
        let dead: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let mistral = server("mistral answered").await;
        let paid = server("the paid host answered").await;
        let log = dir.path().join("qoder-was-run");
        let st = state(
            dir.path(),
            &watched_cli(dir.path(), &log),
            &mistral.base_url,
            &paid.base_url,
        );
        let url = format!("http://{dead}/v1");
        let gateway = local_client_on(
            &|k| (k == "LUCINA_NOTEBOOKS_QWEN_URL").then(|| url.clone()),
            None,
        );
        let nb = pipeline(
            &st,
            Clients {
                primary: primary_client(&st, None, gateway.clone()),
                qwen: gateway,
            },
        );

        let (src, s, reply) = ingest_and_ask(&nb).await;
        assert_ne!(
            s,
            StatusCode::OK,
            "a notebook answered with no gateway to answer with"
        );
        let message = reply["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("the local model is not available"),
            "a notebook without its gateway did not say why: {reply}"
        );

        // The words of a text source need no model, so the source is ready; what the gateway is for is the
        // transformation every source is asked for, and that fails here with the same sentence. The read is
        // the model's work too — `a_notebook_that_has_to_be_read_is_read_on_this_machine` and the two tests
        // after it are that leg.
        let (_, source) = call(&nb, "GET", &format!("/sources/{src}"), None).await;
        assert_eq!(source["status"], "ready", "{source}");
        let (_, insights) = call(&nb, "GET", &format!("/sources/{src}/insights"), None).await;
        let insight = insights["insights"]
            .as_array()
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or(Value::Null);
        assert_eq!(
            insight["status"], "failed",
            "a transformation ran with no model: {insights}"
        );
        assert!(
            insight["error"]
                .as_str()
                .unwrap_or_default()
                .contains("the local model is not available"),
            "the transformation failed for another reason: {insight}"
        );

        assert!(mistral.requests().is_empty(), "a notebook reached Mistral");
        assert!(
            paid.requests().is_empty(),
            "a notebook reached the paid host"
        );
        assert!(
            !log.exists(),
            "a notebook ran the free CLI for want of a gateway"
        );
    }

    /// The setting that names a route off the machine is the owner's, and a word in a request body is not a
    /// selector of anything. The word `deepseek` is what the apps already installed on a phone send as their
    /// default, and round 4 made the server refuse it — which left those apps unable to ask. It means the
    /// default here, the notebook's own route answers it, and the reply is labelled with the route that
    /// answered (TC-C038, round 6, finding 1).
    #[tokio::test]
    async fn the_paid_word_of_an_installed_app_is_answered_on_the_notebook_s_own_route() {
        use lucina_notebooks::llm::Model;
        // The words, as the crate's router reads them: the apps' default word is the default, and a word that
        // names no route of this server is still refused.
        assert_eq!(
            Model::parse(Some("deepseek")),
            Some(Model::Deepseek),
            "the word the shipped apps send as their default was refused"
        );
        assert_eq!(
            Model::parse(Some("deepseek")),
            Model::parse(None),
            "the apps' default word no longer means the default"
        );
        for word in [
            None,
            Some(""),
            Some("default"),
            Some("deepseek"),
            Some("qwen"),
            Some("local"),
        ] {
            assert!(
                Model::parse(word).is_some(),
                "{word:?} is a word an app sends and this server has a route for"
            );
        }
        assert_eq!(
            Model::parse(Some("gpt")),
            None,
            "a word for no route of this server was taken"
        );
        // Which words the owner's own setting takes for a route off the machine.
        assert!(!keeps_documents_local(Some("turn")));
        assert!(!keeps_documents_local(Some("DEEPSEEK ")));
        assert!(keeps_documents_local(None));
        assert!(keeps_documents_local(Some("")));
        assert!(
            keeps_documents_local(Some("local")),
            "the word for this machine stopped meaning this machine"
        );
        assert!(
            keeps_documents_local(Some("deepsekk")),
            "a misspelling is not permission to send a notebook out"
        );

        // And through the route: the request an app on a phone sends, to a server whose provider setting is the
        // default. The two stand-ins name themselves differently, so the label on the answer says which of
        // them answered it (finding 5).
        let dir = tempfile::tempdir().unwrap();
        let local = named_server("the local gateway answered", "qwen3.8:27b-128k").await;
        let mistral = server("mistral answered").await;
        let paid = named_server("the paid host answered", "deepseek-chat").await;
        let log = dir.path().join("qoder-was-run");
        let st = state(
            dir.path(),
            &watched_cli(dir.path(), &log),
            &mistral.base_url,
            &paid.base_url,
        );
        let gateway = local_client_on(
            &|k| (k == "LUCINA_NOTEBOOKS_QWEN_URL").then(|| local.base_url.clone()),
            None,
        );
        let nb = pipeline(
            &st,
            Clients {
                primary: primary_client(&st, None, gateway.clone()),
                qwen: gateway,
            },
        );
        let (s, v) = ask_with_word(&nb, "deepseek").await;
        assert_eq!(
            s,
            StatusCode::OK,
            "the default word of an installed app was refused: {v}"
        );
        assert!(
            v["reply"]["text"]
                .as_str()
                .unwrap_or_default()
                .contains("the local gateway answered"),
            "the apps' word did not answer on the notebook's own route: {v}"
        );
        assert_eq!(
            v["reply"]["model"], "qwen3.8:27b-128k",
            "an answer of this machine is badged with another route's name: {v}"
        );
        assert!(!local.requests().is_empty(), "the gateway was never asked");
        assert!(mistral.requests().is_empty(), "a notebook reached Mistral");
        assert!(
            paid.requests().is_empty(),
            "the apps' default word reached the paid host"
        );
        assert!(
            !log.exists(),
            "the apps' default word ran the free CLI, which is a route off this machine"
        );
    }

    /// The same request with the local gateway down: the plain sentence about the local model, and no route off
    /// this machine hears the question (TC-C038, round 6, finding 1).
    #[tokio::test]
    async fn the_apps_word_with_the_gateway_down_says_so_and_reaches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        // Port 1: nothing can listen on it as a non-root user, unlike a just-dropped ephemeral port,
        // which another of this suite's mock servers can take back before the read runs.
        let dead: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let mistral = server("mistral answered").await;
        let paid = named_server("the paid host answered", "deepseek-chat").await;
        let log = dir.path().join("qoder-was-run");
        let st = state(
            dir.path(),
            &watched_cli(dir.path(), &log),
            &mistral.base_url,
            &paid.base_url,
        );
        let url = format!("http://{dead}/v1");
        let gateway = local_client_on(
            &|k| (k == "LUCINA_NOTEBOOKS_QWEN_URL").then(|| url.clone()),
            None,
        );
        let nb = pipeline(
            &st,
            Clients {
                primary: primary_client(&st, None, gateway.clone()),
                qwen: gateway,
            },
        );
        let (s, v) = ask_with_word(&nb, "deepseek").await;
        assert_ne!(
            s,
            StatusCode::OK,
            "an app asked with no gateway to answer it: {v}"
        );
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("the local model is not available"),
            "the failure does not say the plain sentence: {v}"
        );
        assert!(mistral.requests().is_empty(), "a notebook reached Mistral");
        assert!(
            paid.requests().is_empty(),
            "a notebook reached the paid host for want of a gateway"
        );
        assert!(
            !log.exists(),
            "a notebook ran the free CLI for want of a gateway"
        );
    }

    /// A one-page PDF whose only words are a short invoice: under the 200 characters that send
    /// `LucinaExtractor::file` to the share pipeline for the page, and holding two of the words
    /// `structured::looks_like_invoice` counts. Both halves of a read are in the fixture — the page is read,
    /// and the read has a text model to ask for its fields.
    fn invoice_pdf(path: &Path) {
        use lopdf::content::{Content, Operation};
        use lopdf::{dictionary, Object, Stream};
        let mut doc = lopdf::Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font = doc.add_object(
            dictionary! {"Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica"},
        );
        let resources = doc.add_object(dictionary! {"Font" => dictionary! {"F1" => font}});
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 12.into()]),
                Operation::new("Td", vec![20.into(), 100.into()]),
                Operation::new(
                    "Tj",
                    vec![Object::string_literal(
                        "Fattura 2026/14 - totale da pagare EUR 84,30",
                    )],
                ),
                Operation::new("ET", vec![]),
            ],
        };
        let content = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content, "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 300.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! {"Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1},
            ),
        );
        let catalog = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
        doc.trailer.set("Root", catalog);
        doc.save(path).unwrap();
    }

    /// The reviewer's input, one step past a text source: a document that has to be *read*. With nothing set
    /// the reading runs on this machine too — the extractor a notebook is opened with asks the notebook's own
    /// model for the text work of the read, and never the model her turns run on, nor Mistral, nor the paid
    /// host (TC-C038, finding 1; this is the route round 3 left open and `54964517` wrote into the docs).
    #[tokio::test]
    async fn a_notebook_that_has_to_be_read_is_read_on_this_machine() {
        let dir = tempfile::tempdir().unwrap();
        let local = server("the local gateway answered").await;
        let mistral = server("mistral answered").await;
        let paid = server("the paid host answered").await;
        let log = dir.path().join("qoder-was-run");
        let st = state(
            dir.path(),
            &watched_cli(dir.path(), &log),
            &mistral.base_url,
            &paid.base_url,
        );
        let gateway = local_client_on(
            &|k| (k == "LUCINA_NOTEBOOKS_QWEN_URL").then(|| local.base_url.clone()),
            None,
        );
        let nb = pipeline(
            &st,
            Clients {
                primary: primary_client(&st, None, gateway.clone()),
                qwen: gateway,
            },
        );
        let (_, v) = call(&nb, "POST", "/", Some(json!({ "name": "papers" }))).await;
        let id = v["id"].as_str().unwrap().to_owned();
        // The upload route's own shape, form aside: the file under the source's directory and the row
        // `upload_source` writes for a PDF (`lucina-notebooks/src/api.rs:323-325`). The id is of the shape the
        // route accepts (`ids.rs:29`: `s` and ten hex digits), or the read below is answered with `not_found`.
        let sid = "s5ead000001";
        let files = nb.files_dir(sid);
        std::fs::create_dir_all(&files).unwrap();
        invoice_pdf(&files.join("passport.pdf"));
        nb.store()
            .create_source(
                sid,
                "pdf",
                "passport",
                "upload:passport.pdf",
                "queued",
                "",
                Some("passport.pdf"),
                &[],
            )
            .unwrap();
        nb.store().link_source(&id, sid).unwrap();
        nb.drain().await;

        let (_, source) = call(&nb, "GET", &format!("/sources/{sid}"), None).await;
        assert_eq!(source["status"], "ready", "the read did not run: {source}");
        assert!(
            !local.requests().is_empty(),
            "the notebook's own model never read the document"
        );
        assert!(
            !log.exists(),
            "a notebook's read ran qodercli, which is a route off this machine"
        );
        assert!(
            mistral.requests().is_empty(),
            "a notebook's read reached Mistral"
        );
        assert!(
            paid.requests().is_empty(),
            "a notebook's read reached the paid host"
        );
    }

    /// A fake's address as a picture server is addressed: the root, since the client adds `/v1` itself.
    fn at_root(fake: &crate::fake::Fake) -> String {
        fake.base_url.trim_end_matches("/v1").to_owned()
    }

    /// A page of a scan: a PDF with no text layer of its own and one JPEG in its page's XObjects — the
    /// reviewer's passport-scan shape. The picture is the one `convert` makes, so the read's own thumbnail
    /// step works on it and the file really does have to be *looked at* (`share::extract::pdf`).
    fn scanned_pdf(path: &Path, work: &Path) {
        use lopdf::content::{Content, Operation};
        use lopdf::{dictionary, Object, Stream};
        let jpeg = work.join("page.jpg");
        let made = std::process::Command::new("convert")
            .args(["-size", "64x64", "xc:white"])
            .arg(&jpeg)
            .status();
        assert!(
            made.is_ok_and(|s| s.success()),
            "the scan needs a real JPEG to hold"
        );
        let mut doc = lopdf::Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let image = doc.add_object(Stream::new(
            dictionary! {
                "Type" => Object::Name(b"XObject".to_vec()),
                "Subtype" => Object::Name(b"Image".to_vec()),
                "Width" => 64,
                "Height" => 64,
                "BitsPerComponent" => 8,
                "ColorSpace" => Object::Name(b"DeviceRGB".to_vec()),
                "Filter" => Object::Name(b"DCTDecode".to_vec()),
            },
            std::fs::read(&jpeg).unwrap(),
        ));
        let content = Content {
            operations: vec![
                Operation::new("q", vec![]),
                Operation::new(
                    "cm",
                    vec![
                        300.into(),
                        0.into(),
                        0.into(),
                        300.into(),
                        0.into(),
                        0.into(),
                    ],
                ),
                Operation::new("Do", vec![Object::Name(b"Im1".to_vec())]),
                Operation::new("Q", vec![]),
            ],
        };
        let content = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let resources = doc.add_object(dictionary! { "XObject" => dictionary! { "Im1" => image } });
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content, "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 300.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! {"Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1},
            ),
        );
        let catalog = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
        doc.trailer.set("Root", catalog);
        doc.save(path).unwrap();
    }

    /// The scan above filed where `upload_source` puts it, with the row that starts the ingest.
    async fn upload_scan(nb: &Notebooks, work: &Path) -> String {
        let (_, v) = call(nb, "POST", "/", Some(json!({ "name": "papers" }))).await;
        let id = v["id"].as_str().unwrap().to_owned();
        let sid = "s5c40000001";
        let files = nb.files_dir(sid);
        std::fs::create_dir_all(&files).unwrap();
        scanned_pdf(&files.join("passport.pdf"), work);
        nb.store()
            .create_source(
                sid,
                "pdf",
                "passport",
                "upload:passport.pdf",
                "queued",
                "",
                Some("passport.pdf"),
                &[],
            )
            .unwrap();
        nb.store().link_source(&id, sid).unwrap();
        sid.to_owned()
    }

    /// A scanned page of a notebook, with the owner's share endpoint standing at a fake of its own: the look
    /// happens on this machine's picture model and that address never sees a byte of the page. The fake of the
    /// machine's own server is asked, so this is the read running and not a read that never got that far
    /// (TC-C038, finding 2).
    #[tokio::test]
    async fn a_notebook_s_page_is_not_read_on_the_share_s_address() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let local = server("the local gateway answered").await;
        let mistral = server("mistral answered").await;
        let paid = server("the paid host answered").await;
        let share_picture = server("CATEGORY: photo\nThe share endpoint read it.").await;
        let own_picture = server("CATEGORY: photo\nA white square on this machine.").await;
        let log = dir.path().join("qoder-was-run");
        let st = state_on(
            dir.path(),
            &watched_cli(dir.path(), &log),
            &mistral.base_url,
            &paid.base_url,
            Some(&at_root(&share_picture)),
        );
        let gateway = local_client_on(
            &|k| (k == "LUCINA_NOTEBOOKS_QWEN_URL").then(|| local.base_url.clone()),
            None,
        );
        let (child, pid) = test_support::server_child();
        test_support::hold_server_at(&st, child, Some(pid as i32), false, &at_root(&own_picture))
            .await;
        let nb = pipeline(
            &st,
            Clients {
                primary: primary_client(&st, None, gateway.clone()),
                qwen: gateway,
            },
        );
        let sid = upload_scan(&nb, dir.path()).await;
        nb.drain().await;

        let (_, source) = call(&nb, "GET", &format!("/sources/{sid}?text=1"), None).await;
        assert_eq!(
            source["status"], "ready",
            "the scan did not get read: {source}"
        );
        assert!(
            source["text"]
                .as_str()
                .unwrap_or_default()
                .contains("A white square on this machine"),
            "the page was not read by this machine's picture model: {}",
            source["text"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect::<String>()
        );
        assert!(
            share_picture.requests().is_empty(),
            "a notebook's page went to the endpoint the owner wrote for shares"
        );
        assert!(
            mistral.requests().is_empty() && paid.requests().is_empty(),
            "a notebook reached a cloud route"
        );
        assert!(
            !log.exists(),
            "a notebook ran the free CLI, which is a route off this machine"
        );
    }

    /// The same scan with this machine's picture model standing but answering nothing: the source fails with
    /// the plain sentence the text route says, and it fails before anything is asked — the share's endpoint,
    /// the notebook's own model and the routes off this machine are all empty (TC-C038, finding 2).
    #[tokio::test]
    async fn a_notebook_that_cannot_read_its_picture_says_so_and_sends_nothing() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let local = server("the local gateway answered").await;
        let mistral = server("mistral answered").await;
        let paid = server("the paid host answered").await;
        let share_picture = server("CATEGORY: photo\nThe share endpoint read it.").await;
        let log = dir.path().join("qoder-was-run");
        let st = state_on(
            dir.path(),
            &watched_cli(dir.path(), &log),
            &mistral.base_url,
            &paid.base_url,
            Some(&at_root(&share_picture)),
        );
        let gateway = local_client_on(
            &|k| (k == "LUCINA_NOTEBOOKS_QWEN_URL").then(|| local.base_url.clone()),
            None,
        );
        // The machine's picture model is not there to answer: still `ECONNREFUSED`, the read failing
        // rather than the host being absent, and on a port no other test here can have taken.
        let dead: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let (child, pid) = test_support::server_child();
        test_support::hold_server_at(
            &st,
            child,
            Some(pid as i32),
            false,
            &format!("http://{dead}"),
        )
        .await;
        let nb = pipeline(
            &st,
            Clients {
                primary: primary_client(&st, None, gateway.clone()),
                qwen: gateway,
            },
        );
        let sid = upload_scan(&nb, dir.path()).await;
        nb.drain().await;

        let (_, source) = call(&nb, "GET", &format!("/sources/{sid}"), None).await;
        assert_eq!(
            source["status"], "failed",
            "a scan was called read with no picture model: {source}"
        );
        assert!(
            source["error"]
                .as_str()
                .unwrap_or_default()
                .contains("the local model is not available"),
            "the read failed for another reason: {source}"
        );
        assert!(
            share_picture.requests().is_empty(),
            "a notebook's page went to the endpoint the owner wrote for shares"
        );
        assert!(
            local.requests().is_empty(),
            "a source that was never read still sent its words to a model"
        );
        assert!(
            mistral.requests().is_empty() && paid.requests().is_empty(),
            "a notebook reached a cloud route"
        );
        assert!(
            !log.exists(),
            "a notebook ran the free CLI for want of its picture model"
        );
    }

    /// The reviewer's input for finding 2, read from the notebook on the deployment nezopt actually runs (no
    /// provider set, so her turns answer on the free chain and no turn model is this machine's): the owner set
    /// `LUCINA_VISION_URL` for his shares, this machine's picture server is up under the GPU lease, and a
    /// notebook's scan cannot be read. The read fails with the plain sentence — and the lease it took comes back
    /// to this machine on the way out, counted before the read and after it (TC-C038, round 7, finding 3).
    #[tokio::test]
    async fn a_notebook_s_picture_read_gives_the_gpu_lease_back_behind_a_share_url() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let local = server("the local gateway answered").await;
        let mistral = server("mistral answered").await;
        let paid = server("the paid host answered").await;
        let share_picture = server("CATEGORY: photo\nThe share endpoint read it.").await;
        let log = dir.path().join("qoder-was-run");
        // The machine as the owner runs it: no turn model wired in, which is the state whose text model is not
        // this machine's. The lease a notebook read took is given back to the reader that took it, not to the
        // turn (TC-C038, round 7, finding 3).
        let st = state_on(
            dir.path(),
            &watched_cli(dir.path(), &log),
            &mistral.base_url,
            &paid.base_url,
            Some(&at_root(&share_picture)),
        );
        let gateway = local_client_on(
            &|k| (k == "LUCINA_NOTEBOOKS_QWEN_URL").then(|| local.base_url.clone()),
            None,
        );
        // This machine's picture server: started under the lease, and refusing on loopback — the read
        // failing rather than the host being absent. Port 1 cannot be taken back by another test.
        let dead: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let (child, pid) = test_support::server_child();
        test_support::hold_server_at(
            &st,
            child,
            Some(pid as i32),
            true,
            &format!("http://{dead}"),
        )
        .await;
        assert!(
            test_support::alive(pid),
            "the leased server is up to begin with"
        );
        assert!(
            crate::share::vision::picture_holds_card(&st),
            "this machine holds the card before the read"
        );
        let nb = pipeline(
            &st,
            Clients {
                primary: primary_client(&st, None, gateway.clone()),
                qwen: gateway,
            },
        );
        let sid = upload_scan(&nb, dir.path()).await;
        nb.drain().await;

        let (_, source) = call(&nb, "GET", &format!("/sources/{sid}"), None).await;
        assert_eq!(
            source["status"], "failed",
            "a scan was called read with nothing to read it: {source}"
        );
        assert!(
            source["error"]
                .as_str()
                .unwrap_or_default()
                .contains("the local model is not available"),
            "the read failed for another reason: {source}"
        );
        assert!(
            !test_support::alive(pid),
            "a notebook's picture read left the server it leased holding the card"
        );
        assert!(
            !crate::share::vision::picture_holds_card(&st),
            "the card is still called busy after the read gave up on it"
        );
        assert!(
            share_picture.requests().is_empty(),
            "a notebook's page went to the endpoint the owner wrote for shares"
        );
    }

    /// The reviewer's input for finding 3: this machine's picture model is up and answers later than the read's
    /// budget. The source is not called ready — it fails with the plain sentence, before a word of the page is
    /// asked of any model — and a retry once the model answers in time completes the same source
    /// (TC-C038, round 6, finding 3).
    #[tokio::test]
    async fn a_notebook_whose_picture_read_never_finished_is_not_called_ready() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let local = server("the local gateway answered").await;
        let mistral = server("mistral answered").await;
        let paid = server("the paid host answered").await;
        let slow = slow_server(
            "CATEGORY: photo\nA white square from a model that never got to the line.",
            4000,
        )
        .await;
        let log = dir.path().join("qoder-was-run");
        // The reviewer's input is a picture model slower than the budget, not one that takes minutes: the
        // budget goes to the millisecond scale of a test.
        let mut cfg = config_of(
            dir.path(),
            &watched_cli(dir.path(), &log),
            &mistral.base_url,
            &paid.base_url,
            None,
        );
        cfg.share.vision_budget = Duration::from_millis(300);
        let st = AppState::build(cfg, None).unwrap();
        let gateway = local_client_on(
            &|k| (k == "LUCINA_NOTEBOOKS_QWEN_URL").then(|| local.base_url.clone()),
            None,
        );
        let nb = pipeline(
            &st,
            Clients {
                primary: primary_client(&st, None, gateway.clone()),
                qwen: gateway,
            },
        );
        let (child, pid) = test_support::server_child();
        test_support::hold_server_at(&st, child, Some(pid as i32), false, &at_root(&slow)).await;
        let sid = upload_scan(&nb, dir.path()).await;
        nb.drain().await;

        let (_, source) = call(&nb, "GET", &format!("/sources/{sid}"), None).await;
        assert_eq!(
            source["status"], "failed",
            "a scan whose look never finished was called read: {source}"
        );
        assert!(
            source["error"]
                .as_str()
                .unwrap_or_default()
                .contains("the local model is not available"),
            "the read failed for another reason: {source}"
        );
        assert!(
            local.requests().is_empty()
                && mistral.requests().is_empty()
                && paid.requests().is_empty(),
            "the words of a source that was never read were asked of a model"
        );
        assert!(
            !log.exists(),
            "a notebook ran the free CLI for want of its picture model"
        );

        // The model comes back answering in time: the retry runs the same read again and it completes.
        let quick = server("CATEGORY: photo\nA white square on this machine.").await;
        let (child2, pid2) = test_support::server_child();
        test_support::hold_server_at(&st, child2, Some(pid2 as i32), false, &at_root(&quick)).await;
        let (s, _) = call(&nb, "POST", &format!("/sources/{sid}/retry"), None).await;
        assert_eq!(
            s,
            StatusCode::ACCEPTED,
            "a failed source could not be retried"
        );
        nb.drain().await;

        let (_, done) = call(&nb, "GET", &format!("/sources/{sid}?text=1"), None).await;
        assert_eq!(
            done["status"], "ready",
            "the retry of a read that timed out did not complete the source: {done}"
        );
        assert!(
            done["text"]
                .as_str()
                .unwrap_or_default()
                .contains("A white square on this machine"),
            "the retried page was not read by this machine's picture model: {}",
            done["text"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect::<String>()
        );
    }

    /// The timeout path of the same decision, on the deployment nezopt runs (no provider set, so no turn model is
    /// this machine's): the picture server is up, leased, and answers later than `LUCINA_SHARE_VISION_BUDGET`. The
    /// read gives up and the lease it took comes back with it, counted before the read and after
    /// (TC-C038, round 7, findings 2 and 3).
    #[tokio::test]
    async fn a_notebook_whose_picture_read_never_answered_in_time_gives_the_gpu_lease_back() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let local = server("the local gateway answered").await;
        let mistral = server("mistral answered").await;
        let paid = server("the paid host answered").await;
        let slow = slow_server(
            "CATEGORY: photo\nA page from a model that never got to the line.",
            4000,
        )
        .await;
        let log = dir.path().join("qoder-was-run");
        let mut cfg = config_of(
            dir.path(),
            &watched_cli(dir.path(), &log),
            &mistral.base_url,
            &paid.base_url,
            None,
        );
        // The reviewer's input is a model slower than the budget, not one that takes minutes: the budget goes to
        // the millisecond scale of a test.
        cfg.share.vision_budget = Duration::from_millis(300);
        let st = AppState::build(cfg, None).unwrap();
        let gateway = local_client_on(
            &|k| (k == "LUCINA_NOTEBOOKS_QWEN_URL").then(|| local.base_url.clone()),
            None,
        );
        let nb = pipeline(
            &st,
            Clients {
                primary: primary_client(&st, None, gateway.clone()),
                qwen: gateway,
            },
        );
        let (child, pid) = test_support::server_child();
        test_support::hold_server_at(&st, child, Some(pid as i32), true, &at_root(&slow)).await;
        assert!(
            crate::share::vision::picture_holds_card(&st),
            "the read did not begin with this machine holding the card"
        );
        let sid = upload_scan(&nb, dir.path()).await;
        nb.drain().await;

        let (_, source) = call(&nb, "GET", &format!("/sources/{sid}"), None).await;
        assert_eq!(
            source["status"], "failed",
            "a scan whose look never finished was called read: {source}"
        );
        assert!(
            !test_support::alive(pid),
            "a read that timed out left the server it leased standing"
        );
        assert!(
            !crate::share::vision::picture_holds_card(&st),
            "the card was still called busy after the read timed out"
        );
        assert!(
            !log.exists(),
            "a notebook ran the free CLI for want of its picture model"
        );
    }

    /// A read that *worked* is the path nothing released: a scanned passport is neither a receipt nor an invoice,
    /// so the server this machine leased stayed in the slot until the idle timer took it — and the notebook's next
    /// ask is this same card. The source is ready, the card is free, counted before the read and after
    /// (TC-C038, round 7, finding 2).
    #[tokio::test]
    async fn a_notebook_picture_read_that_answered_gives_the_gpu_lease_back() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let local = server("the local gateway answered").await;
        let mistral = server("mistral answered").await;
        let paid = server("the paid host answered").await;
        let share_picture = server("CATEGORY: photo\nThe share endpoint read it.").await;
        let own_picture = server("CATEGORY: photo\nA white square on this machine.").await;
        let log = dir.path().join("qoder-was-run");
        // The owner's share address set, and no turn model of his own: both halves of the lead's decision.
        let st = state_on(
            dir.path(),
            &watched_cli(dir.path(), &log),
            &mistral.base_url,
            &paid.base_url,
            Some(&at_root(&share_picture)),
        );
        let gateway = local_client_on(
            &|k| (k == "LUCINA_NOTEBOOKS_QWEN_URL").then(|| local.base_url.clone()),
            None,
        );
        let nb = pipeline(
            &st,
            Clients {
                primary: primary_client(&st, None, gateway.clone()),
                qwen: gateway,
            },
        );
        let (child, pid) = test_support::server_child();
        test_support::hold_server_at(&st, child, Some(pid as i32), true, &at_root(&own_picture))
            .await;
        assert!(
            crate::share::vision::picture_holds_card(&st),
            "the read did not begin with this machine holding the card"
        );
        let sid = upload_scan(&nb, dir.path()).await;
        nb.drain().await;

        let (_, done) = call(&nb, "GET", &format!("/sources/{sid}?text=1"), None).await;
        assert_eq!(
            done["status"], "ready",
            "a page this machine read was not called ready: {done}"
        );
        assert!(
            done["text"]
                .as_str()
                .unwrap_or_default()
                .contains("A white square on this machine"),
            "the page was not read by this machine's picture model"
        );
        assert!(
            !test_support::alive(pid),
            "a picture read that worked left the server it leased holding the card"
        );
        assert!(
            !crate::share::vision::picture_holds_card(&st),
            "the card was still called busy after a read that worked"
        );
        assert!(
            share_picture.requests().is_empty(),
            "a notebook's page went to the endpoint the owner wrote for shares"
        );
    }

    /// The fourth path: the read is given up on while its look is in flight, so it reaches no exit of `pdf` at
    /// all. The lease it took is this machine's to return, and the read's own end — however it comes — returns
    /// it. Counted before the read and after it went away (TC-C038, round 7, findings 2 and 3).
    #[tokio::test]
    async fn a_notebook_picture_read_that_was_given_up_on_gives_the_gpu_lease_back() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let local = server("the local gateway answered").await;
        let mistral = server("mistral answered").await;
        let paid = server("the paid host answered").await;
        let slow = slow_server("CATEGORY: photo\nA page that never came back.", 8000).await;
        let log = dir.path().join("qoder-was-run");
        let st = state_on(
            dir.path(),
            &watched_cli(dir.path(), &log),
            &mistral.base_url,
            &paid.base_url,
            None,
        );
        let model = local_client_on(
            &|k| (k == "LUCINA_NOTEBOOKS_QWEN_URL").then(|| local.base_url.clone()),
            None,
        )
        .unwrap();
        let path = dir.path().join("passport.pdf");
        scanned_pdf(&path, dir.path());
        let (child, pid) = test_support::server_child();
        test_support::hold_server_at(&st, child, Some(pid as i32), true, &at_root(&slow)).await;
        assert!(
            crate::share::vision::picture_holds_card(&st),
            "the read did not begin with this machine holding the card"
        );

        let read = tokio::spawn({
            let st = st.clone();
            async move {
                crate::share::extract::pdf(
                    &st,
                    &path,
                    "",
                    false,
                    model.as_ref(),
                    crate::share::vision::Route::ThisMachine,
                )
                .await
            }
        });
        // In flight for real: the look reached this machine's server, which is holding the answer back.
        let mut looking = false;
        for _ in 0..250 {
            if !slow.requests().is_empty() {
                looking = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            looking,
            "the read never asked this machine's picture server"
        );
        read.abort();
        let gone = tokio::time::timeout(Duration::from_secs(5), read).await;
        assert!(
            matches!(&gone, Ok(Err(e)) if e.is_cancelled()),
            "the read was not given up on: {gone:?}"
        );

        // The read's own end hands the release to the runtime, so it is waited for rather than assumed: stopping
        // a leased server is a signal and a reap, well inside this bound.
        let mut free = false;
        for _ in 0..250 {
            if !crate::share::vision::picture_holds_card(&st) {
                free = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            free,
            "a read that was given up on left the card held by the server it leased"
        );
        assert!(
            !test_support::alive(pid),
            "a read that was given up on left the server it leased standing"
        );
    }
}
