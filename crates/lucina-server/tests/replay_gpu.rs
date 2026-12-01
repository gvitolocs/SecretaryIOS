//! LA-R171 / LA-C071 — the 2026-11-29 GPU replay, run against a real `lucina` server BINARY.
//!
//! What is replayed, exactly as it happened: the owner shared a picture of his passlist with the note
//! "extract text from this and save them in lucina secrets". The share started the picture model under
//! `$HOME/bin/gpu-lease run --name lucina-vision --mb 11000 --wait 90 -- <vision binary> … --port N`, and
//! while that process lived the text model answered HTTP 503 with "Qwen GPU is busy (Whisper or another
//! tenant). Retry when VRAM is free." The share ended in error, without the sentence he is owed for that
//! note (TURN-13), and the chat turn right after it — "try again" — answered "Sorry, I got tangled up
//! working out how to handle that message. Could you send it again?" (TURN-22: the busy wait never reached
//! that turn).
//!
//! This is a BLACK BOX. The server runs as a child process, spawned from `LUCINA_REPLAY_BIN` (default the
//! built `lucina`), with `env_clear()`, a temp HOME and a temp data dir, and this test speaks to it over
//! HTTP only. That is also what makes it a replay: the same file runs against an old binary —
//! `LUCINA_REPLAY_BIN=/path/to/older/lucina cargo test -p lucina-server --test replay_gpu -- --nocapture`
//! — and the old server fails steps 1 and 2 with the printed lines showing why. Nothing in the setup
//! depends on a setting added after 981dec5d; `LUCINA_MODEL_BUSY_WAIT_MS` is set and an old binary ignores
//! it.
//!
//! Safety, because this may run on the live host: every path is inside a temp dir, every listener this
//! test opens is on 127.0.0.1 on a port it chose itself (never 8790, 11436, 8000 or another fixed port),
//! every URL, key file and directory the server could reach by default points at a closed loopback port or
//! a path that does not exist, there is no real GPU and no real `gpu-lease` — `$HOME/bin/gpu-lease` is a
//! shell script in the temp HOME that `exec`s a stand-in picture server started from this test binary, and
//! that process *is* the lease: held while it lives, gone when its group is killed. Only process groups
//! this test created are killed, in `Drop`, which a panic runs too. The share goes as self-test traffic, so
//! it reaches neither the owner's chat nor a push.

use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use reqwest::multipart::{Form, Part};
use serde_json::{json, Value};

/// The body the local text model answers with while the picture model holds the card — word for word what
/// the owner's Qwen gateway said on 2026-11-29, and the only body the busy wait will sit out.
const BUSY_BODY: &str = "Qwen GPU is busy (Whisper or another tenant). Retry when VRAM is free.";
/// What LA-C068 owes him for this note, whatever else the turn gets.
const SECRET_SENTENCE: &str = "I don't save secrets from a shared picture or file";
/// His note on the picture, unchanged from the real share.
const NOTE: &str = "extract text from this and save them in lucina secrets";
/// What the stand-in picture model says it read.
const VISION_TEXT: &str =
    "CATEGORY: photo\nA photograph of a sheet of logins; the last line reads X9k-replay-4711.";
/// The answer of the text model once the card is free. A reply carrying it can only have been asked after
/// the lease was given back.
const FREE_ANSWER: &str = "the GPU came free: X9k-replay-4711 is a password, I cannot save it";
/// The child server's own chat token and gateway key — this test's, never one of the owner's.
const CHAT_TOKEN: &str = "replay-chat-token";
const GATEWAY_KEY: &str = "replay-gateway-key";
/// How long the second share keeps the card, so the turn really falls into a busy window.
const HOLD_MS: u64 = 9_000;

/// A real PNG, so the share router — which decides a file's handler from its first bytes, before the name
/// and the mime — sends the part to the image handler and the picture model is started. A made-up header
/// would route it as text, the GPU would never be touched and the failure would not be replayed.
const PNG: &str = "
iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAIGNIUk0AAHomAACAhAAA+gAAAIDoAAB1MAAA6mAA\
ADqYAAAXcJy6UTwAAAADUExURSKqRLnqfr4AAAAHdElNRQfqCx0VMiUSMc26AAAAJXRFWHRkYXRlOmNyZWF0ZQAy\
MDI2LTExLTI5VDIxOjUwOjM3KzAwOjAwwyiRcgAAACV0RVh0ZGF0ZTptb2RpZnkAMjAyNi0xMS0yOVQyMTo1MDoz\
NyswMDowMLJ1Kc4AAAAodEVYdGRhdGU6dGltZXN0YW1wADIwMjYtMTEtMjlUMjE6NTA6MzcrMDA6MDDlYAgRAAAA\
G0lEQVRYw+3BgQAAAADDoPlT3+AEVQEAAAB8AxBAAAEZszF2AAAAAElFTkSuQmCC\
";

/// Set in a stand-in process: the fake `gpu-lease` re-runs this test binary as the picture server.
const ROLE: &str = "LUCINA_REPLAY_ROLE";
const ROLE_VISION: &str = "vision";
/// `{dir}/vision-lease.pid`: written by the stand-in once its port listens, so "this process is alive" is
/// exactly "the lease is held". `{dir}/vision-delay-ms` is the picture answer's delay, set before a share.
const LEASE_PID: &str = "vision-lease.pid";

/// One clock for the test and the processes it starts.
fn clock() -> &'static Instant {
    static CLOCK: OnceLock<Instant> = OnceLock::new();
    CLOCK.get_or_init(Instant::now)
}

fn ms() -> u128 {
    clock().elapsed().as_millis()
}

/// `/proc/<pid>/stat` field 22: when the process started, stable for its whole life, so a pid the kernel
/// recycles can never be mistaken for a lease that is still held.
fn start_time(pid: i32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    Some(
        stat.rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(19)?
            .to_owned(),
    )
}

fn lease_pid(dir: &Path) -> Option<(i32, String)> {
    let text = std::fs::read_to_string(dir.join(LEASE_PID)).ok()?;
    let mut fields = text.split_whitespace();
    Some((fields.next()?.parse().ok()?, fields.next()?.to_owned()))
}

/// Whether the stand-in picture server — the lease — is alive right now.
fn lease_held(dir: &Path) -> bool {
    lease_pid(dir)
        .is_some_and(|(pid, started)| start_time(pid).as_deref() == Some(started.as_str()))
}

/// SIGKILL one process group this test created. An id of 1 or less is refused: a group signal to it would
/// be every process the user may signal.
fn kill_group(pgid: i32) {
    if pgid <= 1 {
        return;
    }
    // SAFETY: the id is the pid of a process this test spawned with `process_group(0)`, so the group is its
    // own, and it is above 1.
    unsafe {
        libc::killpg(pgid, libc::SIGKILL);
    }
}

/// A port nothing is listening on: chosen by the kernel, released at once.
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free loopback port");
    let port = listener.local_addr().expect("a loopback address").port();
    drop(listener);
    port
}

/// Where every URL the server could otherwise call for real ends up.
fn closed_url() -> String {
    format!("http://127.0.0.1:{}", free_port())
}

fn make_dir(parent: &Path, name: &str) -> PathBuf {
    let dir = parent.join(name);
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).expect("write a temp file");
}

fn executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("an executable");
}

fn png_bytes() -> Vec<u8> {
    let b64: String = PNG.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &b64)
        .expect("the embedded picture is valid base64");
    assert!(
        bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "the embedded picture is a PNG ({} bytes)",
        bytes.len()
    );
    bytes
}

/// How often the stand-in picture server was asked to read the picture.
fn picture_asks(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("vision-requests.log"))
        .map(|t| t.lines().count())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// The stand-in picture server: the payload of the fake lease, and the lease itself.
// ---------------------------------------------------------------------------

/// Started by `$HOME/bin/gpu-lease` in place of `llama-server`, on the `--port` the server asked for. It
/// answers `/health` (what the GPU start waits for) and the picture request, and stays alive until the
/// server gives the lease back: while it lives, the text model says the GPU is busy.
#[test]
fn vision_stand_in_role() {
    if std::env::var(ROLE).ok().as_deref() != Some(ROLE_VISION) {
        return; // an ordinary run of this file: the role belongs to another process
    }
    let port: u16 = std::env::var("R_PORT")
        .expect("R_PORT")
        .parse()
        .expect("a port");
    let pidfile = PathBuf::from(std::env::var("R_PIDFILE").expect("R_PIDFILE"));
    let log = std::env::var("R_LOG").unwrap_or_default();
    let delay_ms: u64 = std::env::var("R_DELAY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    // A backstop for a run that dies before its `Drop`: the stand-in leaves on its own, so no lease of
    // this test is left standing for minutes on the owner's machine.
    let hold_secs: u64 = std::env::var("R_HOLD_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(180);
    let pid = std::process::id() as i32;
    let answered = Arc::new(AtomicUsize::new(0));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the stand-in runtime");
    rt.block_on(async move {
        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("vision stand-in: cannot listen on 127.0.0.1:{port}: {e}");
                std::process::exit(91);
            }
        };
        // The lease is held from here: the port answers, so nobody ever sees a lease they cannot use.
        write(
            &pidfile,
            &format!("{pid} {}\n", start_time(pid).unwrap_or_default()),
        );
        let app = Router::new()
            .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
            .route(
                "/v1/chat/completions",
                post({
                    let log = log.clone();
                    let answered = answered.clone();
                    move |Json(body): Json<Value>| {
                        let log = log.clone();
                        let answered = answered.clone();
                        async move {
                            if !log.is_empty() {
                                if let Ok(mut f) = std::fs::OpenOptions::new()
                                    .create(true)
                                    .append(true)
                                    .open(&log)
                                {
                                    let _ = writeln!(
                                        f,
                                        "{} ms: a picture was asked ({} message parts)",
                                        ms(),
                                        body["messages"].as_array().map_or(0, |m| m.len())
                                    );
                                }
                            }
                            // The whole read holds the lease, so one slow answer is a card that stays
                            // busy: exactly the state his turn had to wait out.
                            if answered.fetch_add(1, Ordering::SeqCst) == 0 && delay_ms > 0 {
                                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            }
                            Json(json!({"choices": [{"message": {"content": VISION_TEXT}}]}))
                        }
                    }
                }),
            );
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                tokio::time::sleep(Duration::from_secs(hold_secs)).await;
            })
            .await;
        let _ = std::fs::remove_file(&pidfile);
        std::process::exit(0);
    });
}

// ---------------------------------------------------------------------------
// The stand-in services: the local text model, and the media node.
// ---------------------------------------------------------------------------

/// One text-model ask, as the stand-in saw it: which part of the turn asked, whether the picture model
/// held the card at that instant, and when.
#[derive(Debug, Clone)]
struct Ask {
    kind: &'static str,
    held: bool,
    at_ms: u128,
}

struct Services {
    dir: PathBuf,
    asks: Arc<Mutex<Vec<Ask>>>,
    media: Arc<Mutex<Vec<Value>>>,
}

/// The text model: busy while the lease is held, exactly as the Qwen gateway was, and an ordinary answer
/// once the card is free.
async fn completions(State(sv): State<Arc<Services>>, Json(req): Json<Value>) -> Response {
    let kind = lucina_server::fake::kind_of(&req);
    let held = lease_held(&sv.dir);
    sv.asks.lock().expect("the ask log").push(Ask {
        kind,
        held,
        at_ms: ms(),
    });
    if held {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": {"message": BUSY_BODY}})),
        )
            .into_response();
    }
    // A classification and a plan want JSON; a reply and a tool loop answer in plain text.
    let content = match kind {
        "intent" => json!({"intent":"chat","confidence":0.95,"needs_memory":false,
            "needs_tools":false,"reply_mode":"chat","scope":"all"})
        .to_string(),
        "plan" => json!({"action":"reply","text":FREE_ANSWER}).to_string(),
        _ => FREE_ANSWER.to_owned(),
    };
    (
        StatusCode::OK,
        Json(json!({"choices":[{"finish_reason":"stop",
            "message":{"role":"assistant","content":content}}]})),
    )
        .into_response()
}

/// The media node: it registers the file and says where it lies, so the share reads a real path.
async fn ingest(State(sv): State<Arc<Services>>, Json(req): Json<Value>) -> Json<Value> {
    let mut media = sv.media.lock().expect("the media log");
    media.push(req.clone());
    let n = media.len();
    Json(json!({"item_id": format!("replay-media-{n}"), "duplicate": false}))
}

async fn item_path(State(sv): State<Arc<Services>>, UrlPath(_id): UrlPath<String>) -> Response {
    let media = sv.media.lock().expect("the media log");
    match media.last().and_then(|r| r.get("path")).cloned() {
        Some(path) => {
            Json(json!({"path": path, "kind": "photo", "mime": "image/png"})).into_response()
        }
        None => (StatusCode::NOT_FOUND, "nothing was ingested").into_response(),
    }
}

async fn start_services(dir: &Path, asks: Arc<Mutex<Vec<Ask>>>) -> String {
    let sv = Arc::new(Services {
        dir: dir.to_path_buf(),
        asks,
        media: Default::default(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port for the stand-in services");
    let base = format!(
        "http://{}",
        listener.local_addr().expect("a loopback address")
    );
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post({
                let sv = sv.clone();
                move |Json(r): Json<Value>| completions(State(sv.clone()), Json(r))
            }),
        )
        .route(
            "/chat/completions",
            post({
                let sv = sv.clone();
                move |Json(r): Json<Value>| completions(State(sv.clone()), Json(r))
            }),
        )
        .route(
            "/internal/v1/ingest",
            post({
                let sv = sv.clone();
                move |Json(r): Json<Value>| ingest(State(sv.clone()), Json(r))
            }),
        )
        .route(
            "/internal/v1/items/{id}/path",
            get({
                let sv = sv.clone();
                move |p: UrlPath<String>| item_path(State(sv.clone()), p)
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    base
}

// ---------------------------------------------------------------------------
// The fake `gpu-lease`, and the server child process.
// ---------------------------------------------------------------------------

/// `$HOME/bin/gpu-lease`: the real one takes the card, runs the payload under it and answers when the
/// lease is given back. This one only runs the payload — no GPU, no vendor tool, nothing outside a temp
/// dir — and it `exec`s it, so the process the server spawned *is* the stand-in: same pid, same process
/// group, and the lease held exactly as long as that process lives.
fn write_fake_gpu_lease(home: &Path, dir: &Path) {
    let exe = std::env::current_exe().expect("this test binary");
    let script = format!(
        "#!/bin/sh\n\
         # LA-C071 stand-in for $HOME/bin/gpu-lease: no GPU, no vendor tool, nothing outside {dir}.\n\
         dir=\"{dir}\"\n\
         port=\n\
         prev=\n\
         for a in \"$@\"; do\n\
         \tif [ \"$prev\" = \"--port\" ]; then port=\"$a\"; fi\n\
         \tprev=\"$a\"\n\
         done\n\
         if [ \"$1\" != \"run\" ]; then\n\
         \techo \"gpu-lease stand-in: $*\" >> \"$dir/gpu-lease.log\"\n\
         \texit 0\n\
         fi\n\
         if [ -z \"$port\" ]; then\n\
         \techo \"gpu-lease stand-in: no --port in: $*\" >&2\n\
         \texit 1\n\
         fi\n\
         delay=$(cat \"$dir/vision-delay-ms\" 2>/dev/null)\n\
         if [ -z \"$delay\" ]; then delay=0; fi\n\
         echo \"gpu-lease stand-in: the card is taken for port $port, $delay ms of reading\" \
         >> \"$dir/gpu-lease.log\"\n\
         exec env {role}={vision} R_PORT=\"$port\" R_PIDFILE=\"$dir/{pidfile}\" \\\n\
         \tR_LOG=\"$dir/vision-requests.log\" R_DELAY_MS=\"$delay\" R_HOLD_SECS=180 \\\n\
         \t\"{exe}\" vision_stand_in_role --exact --nocapture\n",
        dir = dir.display(),
        role = ROLE,
        vision = ROLE_VISION,
        pidfile = LEASE_PID,
        exe = exe.display(),
    );
    let path = make_dir(home, "bin").join("gpu-lease");
    write(&path, &script);
    executable(&path);
}

/// `LUCINA_VISION_SERVER_BIN`: never run, because the fake lease starts the stand-in itself. Its name is
/// deliberately not `llama-server` — the startup sweep for orphans matches that name together with the
/// `--mmproj` path, so it can neither match this stand-in nor a picture server of the owner's.
fn write_vision_binary(home: &Path) -> PathBuf {
    let path = make_dir(home, "bin").join("lucina-vision-stand-in");
    write(&path, "#!/bin/sh\nexit 0\n");
    executable(&path);
    path
}

/// The child server and everything it owns.
struct Replay {
    http: reqwest::Client,
    base: String,
    dir: PathBuf,
    data: PathBuf,
    asks: Arc<Mutex<Vec<Ask>>>,
    server: tokio::process::Child,
    /// Held so the temp dir outlives the child that writes in it.
    _tmp: tempfile::TempDir,
}

impl Drop for Replay {
    fn drop(&mut self) {
        // The server's group covers every child it started, the fake lease included; the stand-in the
        // lease `exec`ed shares the group the server gave that spawn. Both are this test's and both go —
        // on a normal end and on a panic alike, since `Drop` runs while the stack unwinds.
        kill_group(self.server.id().map(|p| p as i32).unwrap_or(0));
        // Only a lease this test's own stand-in still holds: a pidfile left by a process that is gone may
        // have had its pid recycled by the kernel, and that group belongs to someone else.
        if let Some((pid, started)) = lease_pid(&self.dir) {
            if start_time(pid).as_deref() == Some(started.as_str()) {
                kill_group(pid);
            }
        }
        let _ = std::fs::remove_file(self.dir.join(LEASE_PID));
    }
}

impl Replay {
    async fn start() -> Replay {
        let tmp = tempfile::tempdir().expect("a temp dir for the replay");
        let dir = tmp.path().to_path_buf();
        let home = make_dir(&dir, "home");
        let data = make_dir(&dir, "data");
        let key = dir.join("gateway.key");
        write(&key, &format!("{GATEWAY_KEY}\n"));

        let asks: Arc<Mutex<Vec<Ask>>> = Default::default();
        let services = start_services(&dir, asks.clone()).await;
        write_fake_gpu_lease(&home, &dir);
        let vision_bin = write_vision_binary(&home);
        write(&dir.join("vision-delay-ms"), "0");
        // His secrets folders, as they were the day this happened: nothing of the real one is
        // scanned, and the only place a backup could land is this temp data dir.
        let keep_backup = make_dir(&data, "keep-backup");

        let off = closed_url();
        let bind = format!("127.0.0.1:{}", free_port());
        let mut cmd = tokio::process::Command::new(
            std::env::var("LUCINA_REPLAY_BIN")
                .unwrap_or_else(|_| env!("CARGO_BIN_EXE_lucina").into()),
        );
        cmd.arg("serve")
            .env_clear()
            .current_dir(&dir)
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", &dir)
            .env("RUST_LOG", "info")
            .env("LUCINA_DATA_DIR", &data)
            .env("LUCINA_BIND", &bind)
            .env("SECRETARY_API_ENABLED", "true")
            .env("SECRETARY_API_TOKEN", CHAT_TOKEN)
            .env("LUCINA_OPERATOR_CHAT_ID", "42")
            // The share, its files and its picture model: all of them this test's own.
            .env("LUCINA_SHARE_GATEWAY_KEY_FILE", &key)
            .env("LUCINA_SHARE_DIR", make_dir(&data, "shares"))
            .env("LUCINA_SECRET_KEEP_BACKUP_DIR", &keep_backup)
            .env("LUCINA_MEDIA_INTERNAL_URL", &services)
            .env("LUCINA_VISION_SERVER_BIN", &vision_bin)
            .env("LUCINA_VISION_MODEL", data.join("no-model.gguf"))
            .env("LUCINA_VISION_MMPROJ", data.join("no-mmproj.gguf"))
            .env("LUCINA_VISION_BUDGET_SECS", "150")
            .env("LUCINA_WHISPER_BIN", dir.join("no-whisper"))
            .env("LUCINA_WHISPER_MODEL", dir.join("no-model.bin"))
            .env("LUCINA_WHISPER_CPU_MODEL", dir.join("no-model.bin"))
            .env("LUCINA_WHISPER_SHORT_MODEL", dir.join("no-model.bin"))
            // The text model is this test's own, on loopback: that is what makes it a local model, which
            // is what the busy wait decides on.
            .env("LUCINA_MODEL_PROVIDER", "deepseek")
            .env("DEEPSEEK_BASE_URL", format!("{services}/v1"))
            .env("DEEPSEEK_API_KEY", "replay-key")
            .env("DEEPSEEK_MODEL", "replay-local-model")
            .env("DEEPSEEK_TIMEOUT_MS", "20000")
            .env("DEEPSEEK_MAX_RETRIES", "0")
            .env("LUCINA_PLANNER", "json")
            .env("LUCINA_TURN_DEADLINE_MS", "90000")
            .env("LUCINA_MODEL_BUSY_WAIT_MS", "30000")
            .env("LUCINA_MEMORY_MODE", "off")
            .env("LUCINA_REMINDERS_WRITER", "local")
            .env("LUCINA_TIMELINE_PATH", data.join("timeline.jsonl"));
        // Everything else she could talk to is switched off.
        for name in [
            "LUCINA_AU",
            "LUCINA_CALLERS",
            "LUCINA_JUNO_TOOLS",
            "LUCINA_JOBS",
            "LUCINA_SCHEDULER",
            "LUCINA_TELEGRAM_ENABLED",
            "LUCINA_DISCORD_ENABLED",
            "LUCINA_NOTES",
            "LUCINA_CALENDAR",
            "LUCINA_TASKS",
            "LUCINA_AVATAR_OUTFIT",
            "LUCINA_APP_NOTIFY",
            "LUCINA_GAME",
            "LUCINA_DRIVE",
            "LUCINA_DELEGATE",
            "LUCINA_MESHY",
            "LUCINA_SHADOW",
            "LUCINA_NODE",
            "LUCINA_NOTEBOOKS",
            "LUCINA_PARCELS",
            "LUCINA_FLAWS",
            "LUCINA_SECRET_KEEP",
            "LUCINA_SECRET_KEEP_AUTO",
            "LUCINA_VAULT_INGEST",
            "LUCINA_VAULT_SYNC",
            "LUCINA_YOUTUBE_REPORTS",
            "LUCINA_ROOT_AUDIT",
            "LUCINA_WEB_CRAWL_ENABLED",
            "LUCINA_COMPUTER_USE_ENABLED",
            "LUCINA_CAPABILITY_HINTS_ENABLED",
            "LUCINA_PROACTIVE_CHECKIN_ENABLED",
            "LUCINA_ORACLE_MONITOR_ENABLED",
            "LUCINA_RICH_REPLIES",
            "LUCINA_FAST_CHAT_ENABLED",
            "LUCINA_SYSTEM_DISCORD",
            "LUCINA_SYSTEM_TELEGRAM",
            "LUCINA_AGGRESSIVE_TOOL_ROUTING",
            "LUCINA_UNSURE_PLAN",
            "LUCINA_JEV_FIRST",
            "LUCINA_JEV_YESNO",
            "LUCINA_JEV_OVER_RULE",
            "LUCINA_PRESENCE_CONTEXT",
            "LUCINA_REMINDERS_ENABLED",
            "GROCERY_OFFER_WATCH_ENABLED",
            "DSH_REMOTE_ENABLED",
            "BOT_HOSPITAL_ENABLED",
            "BOT_HOSPITAL_REPAIR_ENABLED",
            "BOT_HOSPITAL_DAILY_AUDIT_ENABLED",
            "MEMORY_PROVIDER",
            "IMAGE_PROVIDER",
        ] {
            cmd.env(name, "false");
        }
        // Every URL she could call, to a port this test opened and closed again.
        for name in [
            "LUCINA_AU_URL",
            "LUCINA_CALLERS_PUBLIC_URL",
            "LUCINA_CALLERS_IT_URL",
            "LUCINA_NODE_URL",
            "LUCINA_MEDIA_URL",
            "LUCINA_MEMO_URL",
            "LUCINA_GAME_URL",
            "LUCINA_GEMINI_URL",
            "LUCINA_JEV_URL",
            "LUCINA_SECRETARY_SERVER_URL",
            "LUCINA_PUBLIC_URL",
            "LUCINA_MAPS_GEOCODE_URL",
            "LUCINA_MAPS_STATIC_URL",
            "LUCINA_NOMINATIM_URL",
            "LUCINA_OPEN_METEO_URL",
            "LUCINA_OPEN_METEO_GEOCODING_URL",
            "LUCINA_NOTEBOOKS_EMBED_URL",
            "LUCINA_NOTEBOOKS_QWEN_URL",
            "LUCINA_NOTEBOOKS_TTS_URL",
            "LUCINA_NOTEBOOKS_STATUS_URL",
            "LUCINA_NOTEBOOKS_EVENT_URL",
            "LUCINA_NOTEBOOKS_ALERT_URL",
            "LUCINA_PARCEL_SCRAPER_URL",
            "LUCINA_SEARXNG_URL",
            "LUCINA_SECRET_KEEP_QWEN_URL",
            "LUCINA_ABOUT_QWEN_URL",
            "LUCINA_DECIDE_URL",
            "LUCINA_DIAGNOSTICS_URL",
            "LUCINA_REACH_ROUTINE_URL",
            "LUCINA_LAN_URL",
            "LUCINA_LAN_PAGE_ORIGIN",
            "LUCINA_INSTAGRAM_URL",
            "LUCINA_PIXIV_URL",
            "LUCINA_SECRET_KEEP_PLACE",
            "LUCINA_MEDIA_LAB_LINK_BASE",
            "LUCINA_MESHY_TELEGRAM_URL",
            "LUCINA_CLOUDFLARE_TUNNEL_URL",
            "LUCINA_TUNNEL_LOGIN_URL",
            "API_URL",
            "IMAGE2_URL",
            "GPT_IMAGE_URL",
            "COMFYUI_BASE_URL",
            "DSH_REMOTE_URL",
            "GROCERY_DEALS_TJEK_BASE_URL",
            "GROCERY_DATABASE_URL",
            "SALLING_API_BASE_URL",
            "MESHY_API_BASE",
            "BOT_HOSPITAL_POKO_HEALTH_URL",
            "BOT_HOSPITAL_POKO_NEWS_STATE_URL",
            "BOT_HOSPITAL_POKO_SCOUT_RUN_URL",
            "BOT_HOSPITAL_POKO_API_URL",
            "BOT_HOSPITAL_POKO_DOWNLOAD_URL",
            "HONCHO_URL",
            "DEEPSEEK_API_URL",
            "MISTRAL_BASE_URL",
            "RAFFY_BASE_URL",
        ] {
            cmd.env(name, &off);
        }
        // Every file, key and directory she could read or write, to a path that does not exist.
        for name in [
            "LUCINA_PERSONA_PATH",
            "LUCINA_OPERATOR_BRIEF_PATH",
            "LUCINA_RECOVERY_COMPANION_PATH",
            "LUCINA_SHOPPING_CATALOG_PATH",
            "LUCINA_SECRETS_CONFIG",
            "LUCINA_TELEGRAM_TOKEN_FILE",
            "LUCINA_DISCORD_TOKEN_FILE",
            "LUCINA_SECRETARY_SERVICE_TOKEN_FILE",
            "LUCINA_MEMO_SERVICE_TOKEN_FILE",
            "SECRETARY_API_TOKEN_FILE",
            "SECRETARY_GEMINI_KEY_FILE",
            "SECRETARY_APNS_KEY_FILE",
            "LUCINA_NODE_TOKEN_FILE",
            "LUCINA_MAPS_UPSTREAM_KEY_FILE",
            "LUCINA_NOTEBOOKS_QWEN_KEY_FILE",
            "LUCINA_OTP_OWNER_TOKEN_FILE",
            "LUCINA_BROKER_GRANTS_TOKEN_FILE",
            "LUCINA_BROKER_KEEPER_TOKEN_FILE",
            "LUCINA_INSTAGRAM_GATEWAY_SECRET_FILE",
            "LUCINA_PIXIV_GATEWAY_SECRET_FILE",
            "LUCINA_GOOGLE_CLIENT_FILE",
            "LUCINA_DRIVE_TOKEN_FILE",
            "LUCINA_JUNO_CREDENTIAL_FILE",
            "LUCINA_SECRET_GRANTS_FILE",
            "LUCINA_SECRET_KEEP_QWEN_KEY_FILE",
            "LUCINA_SECRET_KEEP_ROOTS",
            "LUCINA_SECRET_KEEP_SCRUB_DIRS",
            "LUCINA_SECRET_KEEP_UNIT_DIRS",
            "LUCINA_JUNO_HTTP_URL",
            "DEEPSEEK_KEY_FILE",
            "DSH_REMOTE_TOKEN_FILE",
            "GROCERY_DATABASE_URL_FILE",
            "LUCINA_VOICE_LEARN_FILE",
            "LUCINA_ROOT_AUDIT_FILE",
            "LUCINA_RECENT_CHAT_PATH",
            "LUCINA_RECENT_SEED_PATH",
            "LUCINA_DISCORD_RECENT_PATH",
            "LUCINA_POKOIN_HANDOFF_PATH",
            "LUCINA_REMINDERS_STORE_PATH",
            "LUCINA_FLAWS_DB",
            "LUCINA_OPS_VAULT_DIR",
            "LUCINA_OPS_STATE_DIR",
            "LUCINA_NOTEBOOKS_DIR",
            "LUCINA_VIDEOS_DIR",
            "LUCINA_VIDEO_WORK_DIR",
            "LUCINA_PRESENCE_DIR",
            "LUCINA_LAN_CERT_DIR",
            "LUCINA_ZCODE_DIR",
            "LUCINA_FROM_MAC_DIR",
            "LUCINA_VAULT_SYNC_DIR",
            "LUCINA_SECRET_KEEP_BACKUP_DIR",
            "LUCINA_SECRET_KEEP_ROOTS",
            "LUCINA_SECRET_KEEP_UNIT_DIRS",
            "LUCINA_SECRET_KEEP_SCRUB_DIRS",
            "LUCINA_UPSTREAM_DATA_DIR",
            "LUCINA_UPSTREAM_REPO",
            "LUCINA_JEV_CAL_DIR",
            "BOT_HOSPITAL_INCIDENT_STORE_PATH",
            "LUCINA_AGENTD_SOCKET",
            "LUCINA_BROKER_SOCKET",
        ] {
            cmd.env(name, dir.join("nothing-that-exists"));
        }
        // Every credential, emptied, so none of the owner's is ever opened.
        for name in [
            "TELEGRAM_BOT_TOKEN",
            "TELEGRAM_BOT_TOKEN_LUCINA",
            "DISCORD_BOT_TOKEN",
            "DISCORD_BOT_TOKEN_LUCINA",
            "LUCINA_INFISICAL_ACCESS_TOKEN",
            "LUCINA_INFISICAL_URL",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "MISTRAL_API_KEY",
            "RAFFY_API_KEY",
            "HONCHO_API_KEY",
            "LUCINA_JUNO_CREDENTIAL",
            "LUCINA_LAN_TOKEN",
            "DSH_TOKEN",
            "DSH_REMOTE_TOKEN",
            "LUCINA_AU_TOKEN",
            "LUCINA_AU_SINK_URL",
            "LUCINA_NODE_TOKEN",
            "LUCINA_BROKER_GRANTS_TOKEN",
            "LUCINA_BROKER_KEEPER_TOKEN",
            "LUCINA_SECRETARY_SERVICE_TOKEN",
            "LUCINA_MEMO_GPU_LEASE",
            "LUCINA_MEMO_WHISPER_CLI",
            "LUCINA_MEMO_WHISPER_MODEL",
            "LUCINA_MEMO_WHISPER_CPU_MODEL",
        ] {
            cmd.env(name, "");
        }

        let log = std::fs::File::create(dir.join("server.log")).expect("the server log");
        let err = log.try_clone().expect("the server log");
        cmd.stdout(Stdio::from(log)).stderr(Stdio::from(err));
        // Its own process group, so `Drop` takes the server and everything under it down together.
        cmd.process_group(0).kill_on_drop(true);
        let server = cmd.spawn().expect("the server starts");

        let mut replay = Replay {
            http: reqwest::Client::new(),
            base: format!("http://{bind}"),
            dir,
            data,
            asks,
            server,
            _tmp: tmp,
        };
        replay.wait_until_listening().await;
        replay
    }

    async fn wait_until_listening(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(60);
        let addr = self.base.trim_start_matches("http://").to_owned();
        while Instant::now() < deadline {
            if TcpListener::bind(&addr).is_err() {
                return; // someone — the server — holds that port now
            }
            if self.server.try_wait().ok().flatten().is_some() {
                panic!(
                    "the server exited before it listened:\n{}",
                    self.tail(&self.dir.join("server.log"))
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!(
            "the server never listened on {addr}:\n{}{}",
            self.tail(&self.dir.join("server.log")),
            self.tail(&self.dir.join("gpu-lease.log"))
        );
    }

    fn tail(&self, file: &Path) -> String {
        let text = std::fs::read_to_string(file).unwrap_or_else(|_| {
            format!(
                "(nothing written to {})",
                file.file_name().and_then(|n| n.to_str()).unwrap_or("?")
            )
        });
        let mut out = format!("--- {} ---\n", file.display());
        let lines: Vec<&str> = text.lines().collect();
        for line in lines[lines.len().saturating_sub(40)..].iter() {
            out.push_str(&line.chars().take(300).collect::<String>());
            out.push('\n');
        }
        out
    }

    /// His note and one picture, as the iOS share sheet sends them. `delay_ms` is how long the picture
    /// model keeps the card, and so how long the lease is held.
    async fn share(&self, id: &str, delay_ms: u64) -> (u16, Value) {
        write(&self.dir.join("vision-delay-ms"), &delay_ms.to_string());
        let form = Form::new()
            .text("shareId", id.to_owned())
            .text("channel", "ios")
            .text("source", "test-replay")
            .text("conversation", "selftest")
            .text("sessionId", "replay-gpu")
            .text("intent", "ask")
            .text("note", NOTE)
            .part(
                "file",
                Part::bytes(png_bytes())
                    .file_name("passlist.png")
                    .mime_str("image/png")
                    .expect("a mime type"),
            );
        let r = self
            .http
            .post(format!("{}/v1/share", self.base))
            .header("x-share-gateway", GATEWAY_KEY)
            .multipart(form)
            .send()
            .await
            .expect("the share is sent");
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    async fn wait_share(&self, id: &str, secs: u64) -> Value {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let v = self
                .http
                .get(format!("{}/v1/share/{id}", self.base))
                .header("x-share-gateway", GATEWAY_KEY)
                .send()
                .await
                .expect("the share status is asked for")
                .json()
                .await
                .unwrap_or(Value::Null);
            if v["status"] != "processing" || Instant::now() >= deadline {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn chat(&self, message: &str) -> (u16, Value) {
        let r = self
            .http
            .post(format!("{}/api/secretary/chat", self.base))
            .bearer_auth(CHAT_TOKEN)
            .json(&json!({"message": message, "sessionId": "replay-gpu-chat", "channel": "ios"}))
            .send()
            .await
            .expect("the turn is sent");
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    fn asks(&self) -> Vec<Ask> {
        self.asks.lock().expect("the ask log").clone()
    }

    /// One line per step, the way the report wants it: the step, the HTTP status, where the share ended,
    /// and what he was told.
    fn report(&self, step: &str, http: u16, share: &Value, reply: &str) {
        println!(
            "[replay] {step} | http={http} | share_status={} | stage={} | card_held={} | reply={reply:?}",
            share["status"].as_str().unwrap_or("(no share)"),
            share["stage"].as_str().unwrap_or("-"),
            lease_held(&self.dir),
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replay_the_gpu_busy_share_and_the_turn_that_followed() {
    if std::env::var(ROLE).is_ok() {
        return; // this process is a stand-in, not the replay
    }
    let replay = Replay::start().await;
    let mut problems: Vec<String> = Vec::new();
    let mut check = |what: &str, ok: bool, got: String| {
        if !ok {
            problems.push(format!("{what} — got {got}"));
        }
    };

    // Which part of a turn each ask came from: intent, plan, reply — the purposes the gateway saw.
    let purposes = |list: &[&Ask]| {
        let mut seen: Vec<&'static str> = Vec::new();
        for a in list {
            if !seen.contains(&a.kind) {
                seen.push(a.kind);
            }
        }
        if seen.is_empty() {
            "nothing".to_owned()
        } else {
            seen.join("+")
        }
    };

    // ---- Step 1: the picture and his note on it.
    let (http1, ack1) = replay.share("replaygpu-step1", 0).await;
    let done1 = replay.wait_share("replaygpu-step1", 150).await;
    let reply1 = done1["reply"].as_str().unwrap_or("").to_owned();
    let asks1 = replay.asks();
    let busy1 = asks1.iter().filter(|a| a.held).count();
    let asked1: Vec<&Ask> = asks1.iter().collect();
    replay.report("step 1  the share of the picture", http1, &done1, &reply1);
    println!(
        "[replay] step 1  | the picture model was asked {} times | the text model was asked {} times \
         ({}), {busy1} of them while it still held the card | the card is back: {}",
        picture_asks(&replay.dir),
        asks1.len(),
        purposes(&asked1),
        !lease_held(&replay.dir),
    );
    println!("[replay] step 1  | the ack was {ack1}");

    // ---- Step 2: a second share keeps the card alive, and "try again" falls into that window.
    let (http2, ack2) = replay.share("replaygpu-step2", HOLD_MS).await;
    let until = Instant::now() + Duration::from_secs(90);
    while !lease_held(&replay.dir) && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let held_when_asked = lease_held(&replay.dir);
    let from = ms();
    let (http_chat, body) = replay.chat("try again").await;
    let to = ms();
    let reply_chat = body["data"]["reply"].as_str().unwrap_or("").to_owned();
    let done2 = replay.wait_share("replaygpu-step2", 150).await;
    let reply2 = done2["reply"].as_str().unwrap_or("").to_owned();
    let asks = replay.asks();
    let in_turn: Vec<&Ask> = asks
        .iter()
        .filter(|a| a.at_ms >= from && a.at_ms <= to)
        .collect();
    let busy_in_turn = in_turn.iter().filter(|a| a.held).count();
    replay.report(
        "step 2a the second share holds the card",
        http2,
        &done2,
        &reply2,
    );
    replay.report(
        "step 2b his turn in that window",
        http_chat,
        &Value::Null,
        &reply_chat,
    );
    println!(
        "[replay] step 2b | the card was held when he sent it: {held_when_asked} | his turn asked the \
         model {} times ({}), {busy_in_turn} of them met \"GPU is busy\" | {} ms of waiting",
        in_turn.len(),
        purposes(&in_turn),
        to - from,
    );
    println!("[replay] step 3  | the acks were {ack1} and {ack2}");

    // ---- The verdicts, once every line is printed.
    check(
        "step 1: the share of the picture ends successfully",
        done1["status"] == "done",
        format!("{http1} {ack1} {done1}"),
    );
    check(
        "step 1: he is told a secret is not saved from a shared picture",
        reply1.contains(SECRET_SENTENCE),
        reply1.clone(),
    );
    check(
        "step 1: the turn reached the text model, so the card came back first",
        reply1.contains(FREE_ANSWER),
        format!(
            "{} picture asks, reply {reply1:?}",
            picture_asks(&replay.dir)
        ),
    );
    check(
        "step 1: the picture really went through the GPU path",
        picture_asks(&replay.dir) > 0,
        format!("{} picture asks", picture_asks(&replay.dir)),
    );
    check(
        "step 1: no text-model ask happened while the picture model held the card",
        !asks1.is_empty() && busy1 == 0,
        format!("{busy1} of {} asks met the busy answer", asks1.len()),
    );
    check(
        "step 2: the second share holds the card while the turn runs",
        held_when_asked,
        "the picture model never started".to_owned(),
    );
    check(
        "step 2: his turn really met the busy answer",
        busy_in_turn > 0,
        format!("{in_turn:?}"),
    );
    check(
        "step 2: the turn waited for the card and answered",
        http_chat == 200 && reply_chat.contains(FREE_ANSWER),
        format!("{http_chat} {body}"),
    );
    check(
        "step 2: the turn is not the tangled-up line",
        !reply_chat.contains("tangled up") && !reply_chat.contains("viklet mig"),
        reply_chat.clone(),
    );
    check(
        "step 2: the second share ends successfully too, with the same sentence",
        done2["status"] == "done" && reply2.contains(SECRET_SENTENCE),
        format!("{done2}"),
    );
    check(
        "the card is back in his hands: no picture model of this test is alive",
        !lease_held(&replay.dir),
        replay.dir.join(LEASE_PID).display().to_string(),
    );

    if !problems.is_empty() {
        panic!(
            "the replay did not hold:\n- {}\n\n{}{}{}",
            problems.join("\n- "),
            replay.tail(&replay.dir.join("server.log")),
            replay.tail(&replay.data.join("vision-server.log")),
            replay.tail(&replay.dir.join("gpu-lease.log")),
        );
    }
}
