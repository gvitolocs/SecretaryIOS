//! LA-C060 (AGENT-15): when the model provider refuses the call, the owner's chat says so in one
//! plain sentence — in the turn's language, never with the provider's own words. The fake DeepSeek
//! refuses every call of the turn (`status` in its script), as the account did on 2026-11-26.
//!
//! The chat turn is the easy one; the rest of the file walks the other paths that answer the owner
//! with a model failure: the share turn, a queued job, a stranger's document, a tool the app cannot
//! run, the tools loop and the Discord skill report.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use common::{harness, script, H};
use lucina_discord::cache::SharedCache;
use lucina_discord::rest::{perm, ChannelKind, DiscordRest};
use lucina_discord::routing::Inbound;
use lucina_llm::KeySource;
use lucina_server::discord::testing::RecordingRest;
use lucina_server::discord::Bot as DiscordBot;
use lucina_server::telegram::Bot;
use lucina_server::PlannerMode;
use lucina_telegram::BotApi;
use reqwest::multipart::Form;
use serde_json::{json, Value};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// What the provider wrote on 2026-11-26. None of these words belong in the owner's reply.
const BODY: &str = r#"{"error":{"message":"Insufficient Balance (request_id: 8a1b2c)","type":"insufficient_balance_error"}}"#;

/// The one plain sentence for a model failure that is not a known class (`planner::model_failure_text`).
const PLAIN_EN: &str = "My model call did not go through, so I can't answer right now.";
const PLAIN_DA: &str = "Mit modelkald gik ikke, så jeg kan ikke svare lige nu.";

/// The class sentence for an account out of credit (`planner::model_refusal_text`, 402).
const CREDIT_EN: &str = "My model account is out of credit, so I can't answer right now.";
const CREDIT_DA: &str = "Min modelkonto er løbet tør for kredit, så jeg kan ikke svare lige nu.";

// ---- the gateway's busy answer (LA-C066, TURN-15)

/// What the local gateway writes while the card is taken. None of it belongs in the owner's reply.
const BUSY_BODY: &str = "GPU is busy";

/// The busy answer with nothing of hers on the card, and with her own note on the share.
const CARD_EN: &str = "Another job is using the graphics card my model needs, so I can't answer yet. Try again in a few minutes.";
const CARD_DA: &str = "Et andet job bruger grafikkortet, som min model har brug for, så jeg kan ikke svare endnu. Prøv igen om nogle minutter.";
const NOT_RUN_EN: &str = "I did not carry out your instruction; send it again.";
const NOT_RUN_DA: &str = "Jeg har ikke udført din besked; send den igen.";

/// The system text of a request the fake recorded.
fn system_of(req: &Value) -> String {
    req["messages"]
        .as_array()
        .and_then(|m| m.iter().find(|x| x["role"] == "system"))
        .and_then(|x| x["content"].as_str())
        .unwrap_or_default()
        .to_owned()
}

/// What the turn asked the model, one line each: its prompt family and the head of its system text.
fn asked(h: &H) -> Vec<String> {
    h.fake
        .requests()
        .iter()
        .map(|r| {
            let head: String = system_of(r)
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(70)
                .collect();
            format!("{} | {head}", lucina_server::fake::kind_of(r))
        })
        .collect()
}

/// A model call of kind `kind` that the provider answers with `status` and its own body.
fn refusal(kind: &str, status: u16) -> Value {
    json!({"kind": kind, "status": status, "body": BODY})
}

/// A turn whose intent and plan are settled and whose every reply call is refused with `status`.
fn planned_reply(plan: &str, status: u16) -> Value {
    json!({"rules": [
        {"kind": "intent", "content": "{\"intent\":\"unknown\",\"confidence\":0.2,\"reply_mode\":\"full_plan\"}"},
        {"kind": "plan", "content": plan},
        refusal("reply", status)
    ]})
}

/// A plain chat message each way: no tier-0 rule takes it, so the turn always reaches the model.
const EN: &str = "How are you feeling?";
const DA: &str = "Hvad laver du?";

const NO_LEAK: &[&str] = &[
    "Insufficient",
    "Balance",
    "request_id",
    "8a1b2c",
    "error",
    "model HTTP",
    "402",
    "deepseek",
    "sk-",
];

fn says_nothing_of_the_provider(reply: &str) {
    for leak in NO_LEAK {
        assert!(
            !reply.contains(leak),
            "the owner was told {leak:?}: {reply}"
        );
    }
}

/// The owner's reply for a turn whose every model call the provider answers with `status`.
async fn reply_when(status: u16, message: &str) -> String {
    let h = harness(
        script(json!({"default": {"status": status, "body": BODY}})),
        |_| {},
    )
    .await;
    let data = h.chat(message).await;
    let reply = data["reply"].as_str().unwrap_or_default().to_owned();
    says_nothing_of_the_provider(&reply);
    reply
}

/// The same, with the model client configured otherwise (no key, nothing listening, too slow).
async fn reply_with(
    message: &str,
    s: Value,
    tweak: impl FnOnce(&mut lucina_server::Config),
) -> String {
    let h = harness(script(s), tweak).await;
    let data = h.chat(message).await;
    let reply = data["reply"].as_str().unwrap_or_default().to_owned();
    says_nothing_of_the_provider(&reply);
    reply
}

#[tokio::test]
async fn an_account_out_of_credit_is_said_plainly() {
    assert_eq!(
        reply_when(402, EN).await,
        "My model account is out of credit, so I can't answer right now."
    );
    assert_eq!(
        reply_when(402, DA).await,
        "Min modelkonto er løbet tør for kredit, så jeg kan ikke svare lige nu."
    );
}

#[tokio::test]
async fn a_refused_sign_in_is_said_plainly() {
    for status in [401u16, 403] {
        assert_eq!(
            reply_when(status, EN).await,
            "My model sign-in was refused, so I can't answer right now.",
            "HTTP {status}"
        );
        assert_eq!(
            reply_when(status, DA).await,
            "Mit model-login blev afvist, så jeg kan ikke svare lige nu.",
            "HTTP {status}"
        );
    }
}

#[tokio::test]
async fn the_limit_is_said_plainly() {
    assert_eq!(
        reply_when(429, EN).await,
        "My model is over its limit right now. Try again in a little while."
    );
    assert_eq!(
        reply_when(429, DA).await,
        "Min model har nået sin grænse lige nu. Prøv igen om lidt."
    );
}

#[tokio::test]
async fn a_model_that_is_down_is_said_plainly() {
    for status in [500u16, 503] {
        assert_eq!(
            reply_when(status, EN).await,
            "I can't reach my model right now. Try again in a little while.",
            "HTTP {status}"
        );
    }
    assert_eq!(
        reply_when(503, DA).await,
        "Jeg kan ikke nå min model lige nu. Prøv igen om lidt."
    );
}

#[tokio::test]
async fn an_unreachable_model_is_said_plainly() {
    // Transport: nothing listens on the port the client is pointed at.
    let transport = reply_with(EN, json!({}), |cfg| {
        cfg.deepseek.base_url = "http://127.0.0.1:1/v1".into();
    })
    .await;
    assert_eq!(
        transport,
        "I can't reach my model right now. Try again in a little while."
    );
    let danish = reply_with(DA, json!({}), |cfg| {
        cfg.deepseek.base_url = "http://127.0.0.1:1/v1".into();
    })
    .await;
    assert_eq!(
        danish,
        "Jeg kan ikke nå min model lige nu. Prøv igen om lidt."
    );
}

#[tokio::test]
async fn a_model_that_never_answers_is_said_plainly() {
    // Timeout: the fake holds every answer past the client's own timeout.
    let slow = |cfg: &mut lucina_server::Config| cfg.deepseek.timeout = Duration::from_millis(150);
    assert_eq!(
        reply_with(EN, json!({"default": {"delayMs": 600}}), slow).await,
        "I can't reach my model right now. Try again in a little while."
    );
}

#[tokio::test]
async fn a_missing_key_is_said_plainly() {
    let no_key = |cfg: &mut lucina_server::Config| cfg.deepseek.key = KeySource::None;
    assert_eq!(
        reply_with(EN, json!({}), no_key).await,
        "I have no model key set up, so I can't answer."
    );
    assert_eq!(
        reply_with(DA, json!({}), |cfg| cfg.deepseek.key = KeySource::None).await,
        "Jeg har ingen modelnøgle sat op, så jeg kan ikke svare."
    );
}

/// The gateway's own secret and share dir, as tests/share.rs sets them.
fn share_config(c: &mut lucina_server::Config) {
    c.share.dir = c.data_dir.join("shares");
    c.share.key_file = Some(c.data_dir.join("share.key"));
    std::fs::write(
        c.share.key_file.as_ref().unwrap(),
        "  gateway-test-secret\n",
    )
    .unwrap();
    c.share.test_allow_loopback = true;
}

/// A text share through the gateway route, waited out to the state the owner's app reads. The share
/// turn always offers tools, so it is the `agent` call of `rules` that the turn fails on.
async fn shared(rules: Value, id: &str, note: &str) -> Value {
    let h = harness(script(rules), share_config).await;
    let ack = h
        .http
        .post(format!("{}/v1/share", h.base))
        .header("x-share-gateway", "gateway-test-secret")
        .multipart(
            Form::new()
                .text("shareId", id.to_owned())
                .text("channel", "ios")
                .text("note", note.to_owned())
                .text("text", "Bolletta luce\nTotale da pagare 84,30 EUR"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(ack.status(), 202, "{id}");
    tokio::time::timeout(Duration::from_secs(60), async move {
        loop {
            let v: Value = h
                .http
                .get(format!("{}/v1/share/{id}", h.base))
                .header("x-share-gateway", "gateway-test-secret")
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if v["status"] != "processing" {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("share {id} never finished"))
}

/// A share: the owner's own words are classified first, then `answer` is what the tool loop gets.
fn share_turn(answer: Value) -> Value {
    json!({"rules": [
        {"kind": "intent", "content": "{\"intent\":\"chat\",\"confidence\":0.95,\"reply_mode\":\"chat\",\"needs_tools\":false}"},
        answer
    ]})
}

#[tokio::test]
async fn a_share_that_fails_with_a_status_nobody_named_is_said_plainly() {
    for status in [400u16, 404, 422] {
        let done = shared(
            share_turn(refusal("agent", status)),
            &format!("share-status-{status}"),
            "what is this?",
        )
        .await;
        assert_eq!(done["status"], "error", "{status}: {done}");
        let reply = done["reply"].as_str().unwrap_or_default();
        assert_eq!(reply, PLAIN_EN, "{status}: {done}");
        says_nothing_of_the_provider(reply);
    }
    let danish = shared(
        share_turn(refusal("agent", 422)),
        "share-status-422-da",
        "hvad er det her?",
    )
    .await;
    assert_eq!(danish["reply"], PLAIN_DA, "{danish}");
}

#[tokio::test]
async fn a_share_whose_answer_cannot_be_read_is_said_plainly() {
    // A 200 that is no completion at all: a Decode error, which is not the provider refusing. The
    // owner used to be told `{e}`, and `{e}` is the text of the answer that could not be read.
    let done = shared(
        share_turn(
            json!({"kind": "agent", "status": 200, "body": "<html>the gateway hiccuped</html>"}),
        ),
        "share-decode",
        "what is this?",
    )
    .await;
    assert_eq!(done["status"], "error", "{done}");
    let reply = done["reply"].as_str().unwrap_or_default();
    assert_eq!(reply, PLAIN_EN, "{done}");
    says_nothing_of_the_provider(reply);
}

#[tokio::test]
async fn a_share_out_of_credit_says_the_credit_sentence() {
    let done = shared(
        share_turn(refusal("agent", 402)),
        "share-credit",
        "what is this?",
    )
    .await;
    assert_eq!(done["reply"], CREDIT_EN, "{done}");
    says_nothing_of_the_provider(done["reply"].as_str().unwrap());
}

/// The DeepSeek Harness is retired: a `cursor_task` job runs as a Lucina Agents run, so a queued job
/// gets a stand-in daemon on a private unix socket (the live daemon is never touched) and a workspace
/// a test may write to. Every agent it is asked for is one that already finished.
fn agentd() -> &'static std::path::Path {
    static ONCE: OnceLock<std::path::PathBuf> = OnceLock::new();
    ONCE.get_or_init(|| {
        // Leaked: the socket lives as long as the process, shared by every harness of this binary.
        let dir = Box::leak(Box::new(tempfile::tempdir().unwrap()));
        let socket = dir.path().join("agentd.sock");
        std::env::set_var("LUCINA_WORK_WORKSPACE", dir.path().join("workspace"));
        std::env::set_var("LUCINA_AGENTD_SOCKET", &socket);
        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                std::thread::spawn(move || {
                    let mut rd = BufReader::new(conn.try_clone().unwrap());
                    let mut line = String::new();
                    if rd.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut words = line.split_whitespace();
                    let method = words.next().unwrap_or("").to_owned();
                    let path = words.next().unwrap_or("").to_owned();
                    loop {
                        let mut h = String::new();
                        if rd.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                            break;
                        }
                    }
                    let tail = path.split('?').next().unwrap_or("");
                    let out = match (method.as_str(), tail) {
                        ("POST", "/agents") => json!({"id": "ag-1", "status": "running"}),
                        (_, p) if p.ends_with("/wait") => json!({
                            "status": "idle",
                            "lastMessage": "the logs look fine"
                        }),
                        _ => json!({"id": "ag-1", "status": "idle"}),
                    };
                    let text = out.to_string();
                    let _ = conn.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                            text.len()
                        )
                        .as_bytes(),
                    );
                });
            }
        });
        socket
    })
}

/// The job record once its own task has settled it.
async fn settled_job(h: &H, id: &str) -> (String, Option<String>) {
    for _ in 0..600 {
        if let Ok(Some(job)) = h.state.jobs.find(id) {
            if job.status == "error" || job.status == "done" {
                return (job.status, job.error);
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("job {id} never finished");
}

/// A queued job: the agent ran, and the call that has to tell the owner about it is refused. This
/// text reaches the job record, his timeline and his phone, so it is the class of the failure — the
/// provider's body went to `e.to_string()`, which is what used to be written here.
#[tokio::test]
async fn a_queued_job_that_cannot_report_says_the_class_of_the_failure() {
    let _agentd = agentd();
    let h = harness(
        script(planned_reply(
            r#"{"action":"cursor_task","prompt":"check the build logs"}"#,
            402,
        )),
        |_| {},
    )
    .await;
    let data = h
        .chat("use the harness on nezopt to look at what broke in the nightly export")
        .await;
    let id = data["job"]["id"].as_str().unwrap_or_default().to_owned();
    assert!(
        !id.is_empty(),
        "no job was queued: {data}, the fake saw {:?}",
        asked(&h)
    );
    let (status, error) = settled_job(&h, &id).await;
    assert_eq!(status, "error", "{data}");
    let error = error.unwrap_or_default();
    assert_eq!(error, CREDIT_EN, "{error}");
    says_nothing_of_the_provider(&error);
    let texts: Vec<String> = h
        .timeline_lines()
        .iter()
        .map(|i| i["text"].as_str().unwrap_or("").to_owned())
        .collect();
    assert!(
        texts.contains(&format!("Lucina Agents task failed: {CREDIT_EN}")),
        "{texts:?}"
    );
}

/// The job runs in a task of its own, outside the turn, where `turn_lang()` reads empty: the line of
/// the turn that queued it travels with it, so a Danish turn is answered in Danish — and a failure of
/// no known class is the plain sentence, not the provider's words.
#[tokio::test]
async fn a_queued_job_says_its_failure_in_the_language_of_its_turn() {
    let _agentd = agentd();
    let h = harness(
        script(planned_reply(
            r#"{"action":"cursor_task","prompt":"check the build logs"}"#,
            422,
        )),
        |_| {},
    )
    .await;
    let data = h.chat("kan du lige tjekke build-logfilerne").await;
    let id = data["job"]["id"].as_str().unwrap_or_default().to_owned();
    assert!(!id.is_empty(), "no job was queued: {data}");
    let (status, error) = settled_job(&h, &id).await;
    assert_eq!(status, "error", "{data}");
    let error = error.unwrap_or_default();
    assert_eq!(error, PLAIN_DA, "{error}");
    says_nothing_of_the_provider(&error);
}

const BOT_TOKEN: &str = "555:TEST_BOT_SECRET";

/// The Bot API calls a document turn makes: the download and the answers.
async fn bot_api() -> MockServer {
    let api = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path_regex(r"/sendMessage$"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"ok": true, "result": {"message_id": 1}})),
        )
        .mount(&api)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"/(sendChatAction|getMe|getFile|deleteMessage)$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"ok": true, "result": {"id": 555, "username": "Lucina00_bot", "url": "", "file_id": "D1", "file_path": "documents/file_1.txt", "file_size": 40}}),
        ))
        .mount(&api)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"/file/bot.*/documents/file_1\.txt$"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("Bolletta luce\nTotale da pagare 84,30 EUR\n"),
        )
        .mount(&api)
        .await;
    api
}

async fn sent(api: &MockServer) -> Vec<Value> {
    api.received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path().ends_with("/sendMessage"))
        .map(|r| r.body_json::<Value>().unwrap())
        .collect()
}

fn telegram_config(c: &mut lucina_server::Config) {
    c.telegram.enabled = true;
    c.telegram.allowed_chat_ids = vec!["42".into(), "-100".into()];
    c.telegram.operator_chat_id = Some("42".into());
    c.telegram_token = Some(BOT_TOKEN.into());
    c.telegram.lock_dir = Some(c.data_dir.join("locks"));
}

/// A document shared into a group Lucina is allowed in, by someone who is not the owner: no tools,
/// an answer from the extracted text only. When that call fails he used to be answered with nothing
/// at all — an empty string. The class of the failure is what he reads now.
#[tokio::test]
async fn a_strangers_document_says_the_failure_instead_of_nothing() {
    let h = harness(
        script(json!({"rules": [
            {"kind": "intent", "content": "{\"intent\":\"chat\",\"confidence\":0.95,\"reply_mode\":\"chat\",\"needs_tools\":false}"},
            refusal("reply", 402)
        ]})),
        telegram_config,
    )
    .await;
    let api = bot_api().await;
    let bot = Bot::new(
        h.state.clone(),
        BotApi::with_base_url(BOT_TOKEN.into(), &api.uri()),
    );
    bot.clone()
        .handle(json!({"update_id": 9, "message": {
            "message_id": 9, "date": 1_790_000_000,
            "chat": {"id": -100, "type": "supergroup", "title": "Famiglia"},
            "from": {"id": 77, "is_bot": false, "first_name": "Anna"},
            "caption": "what does this bill say?",
            "document": {"file_id": "D1", "file_unique_id": "DU1", "file_name": "bolletta.txt", "mime_type": "text/plain", "file_size": 40}
        }}))
        .await;
    let s = sent(&api).await;
    assert_eq!(s.len(), 1, "{s:?}");
    let text = s[0]["text"].as_str().unwrap_or_default();
    assert_eq!(text, CREDIT_EN, "{s:?}");
    says_nothing_of_the_provider(text);
}

/// A tool this Lucina cannot run: the answer used to blame the tool for a call the model refused.
#[tokio::test]
async fn a_tool_the_app_cannot_run_names_the_refusal_and_not_the_tool() {
    let h = harness(
        script(planned_reply(
            r#"{"action":"discord_admin_task","operation":"server_summary"}"#,
            402,
        )),
        |_| {},
    )
    .await;
    let data = h.chat("set up the support channel on my discord").await;
    let reply = data["reply"].as_str().unwrap_or_default();
    assert_eq!(reply, CREDIT_EN, "{data}");
    says_nothing_of_the_provider(reply);
    assert!(
        !reply.contains("I cannot do that"),
        "the tool was blamed for the model: {reply}"
    );
    // Proof that the turn really reached that arm: its system text named the missing tool. (Matched
    // on the decoded system text — `Value::to_string` would escape the quotes around the action.)
    let named = h
        .fake
        .requests()
        .iter()
        .any(|r| system_of(r).contains("This request needs the"));
    assert!(named, "the fake saw {:?}", asked(&h));
}

/// The tools loop (no JSON planner): its own answer and the reply call that follows it are both
/// refused, so the turn ends on the class sentence rather than on "I misread that turn".
#[tokio::test]
async fn the_tools_loop_says_the_class_when_it_cannot_answer() {
    let reply = reply_with(EN, json!({"default": {"status": 402, "body": BODY}}), |c| {
        c.planner = PlannerMode::Tools
    })
    .await;
    assert_eq!(reply, CREDIT_EN);
    let danish = reply_with(DA, json!({"default": {"status": 402, "body": BODY}}), |c| {
        c.planner = PlannerMode::Tools
    })
    .await;
    assert_eq!(danish, CREDIT_DA);
}

/// The Discord skill report: the admin task ran, and the call that has to put it into words is
/// refused. `tests/discord.rs` is the shape this follows.
#[tokio::test]
async fn a_skill_report_the_model_refused_says_the_class() {
    const BOT: u64 = 900;
    const OWNER: u64 = 4242;
    let h = harness(
        script(json!({"rules": [
            {"kind": "intent", "contains": "riassunto", "content": "{\"intent\":\"unknown\",\"confidence\":0.2,\"reply_mode\":\"full_plan\"}"},
            {"kind": "plan", "contains": "riassunto", "content": "{\"action\":\"discord_admin_task\",\"operation\":\"server_summary\",\"ack\":\"Controllo il server.\"}"},
            refusal("reply", 402)
        ]})),
        |c| {
            c.discord.enabled = true;
            c.owner_discord_user_id = Some(OWNER.to_string());
            c.telegram.operator_chat_id = Some("42".into());
        },
    )
    .await;
    let rest = Arc::new(RecordingRest::new(5, "Casa", 1));
    rest.add_role(5, "@everyone", perm::VIEW_CHANNEL);
    rest.add_role(500, "Bots", perm::MANAGE_CHANNELS);
    rest.add_member(BOT, "Lucina", vec![500]);
    rest.add_member(OWNER, "Giuseppe", vec![]);
    rest.add_channel(20, "Ops", ChannelKind::Category, None);
    rest.add_channel(10, "admin", ChannelKind::Text, Some(20));
    let bot = DiscordBot::new(
        h.state.clone(),
        rest.clone() as Arc<dyn DiscordRest>,
        SharedCache::default(),
    );
    let m = Inbound {
        message_id: 12,
        channel_id: 10,
        guild_id: Some(5),
        author_id: OWNER,
        author_username: "giuseppe".into(),
        content: format!("<@{BOT}> fammi un riassunto del server"),
        mentions: vec![BOT],
        bot_id: BOT,
        ..Inbound::default()
    };
    bot.clone().handle(m).await;
    let msgs = rest.sent();
    let texts: Vec<&str> = msgs.iter().map(|s| s.1.as_str()).collect();
    assert!(
        texts.contains(&CREDIT_EN),
        "the skill report was not said by its class: {msgs:?}"
    );
    for text in &texts {
        says_nothing_of_the_provider(text);
    }
    // The admin task itself ran: the skill reply call carried its result.
    let skill = h
        .fake
        .requests()
        .iter()
        .map(|r| r.to_string())
        .find(|r| r.contains("Internal skill result"))
        .expect("the skill reply request");
    assert!(skill.contains("Text channels"), "{skill}");
}

/// [`share_config`] with no wait for a card that stays taken: these tests are about the answer the
/// owner is left with, not about the retry that got there.
fn busy_share_config(c: &mut lucina_server::Config) {
    share_config(c);
    c.model_busy_wait = Duration::ZERO;
}

/// A share, as `shared` does, with the busy wait off.
async fn busy_shared(rules: Value, id: &str, note: &str) -> Value {
    let h = harness(script(rules), busy_share_config).await;
    let ack = h
        .http
        .post(format!("{}/v1/share", h.base))
        .header("x-share-gateway", "gateway-test-secret")
        .multipart(
            Form::new()
                .text("shareId", id.to_owned())
                .text("channel", "ios")
                .text("note", note.to_owned())
                .text("text", "Bolletta luce\nTotale da pagare 84,30 EUR"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(ack.status(), 202, "{id}");
    tokio::time::timeout(Duration::from_secs(60), async move {
        loop {
            let v: Value = h
                .http
                .get(format!("{}/v1/share/{id}", h.base))
                .header("x-share-gateway", "gateway-test-secret")
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if v["status"] != "processing" {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("share {id} never finished"))
}

/// The busy answer of the local gateway, whatever call of the turn it meets.
fn busy_turn(answer: Value) -> Value {
    json!({"rules": [
        {"kind": "intent", "content": "{\"intent\":\"chat\",\"confidence\":0.95,\"reply_mode\":\"chat\",\"needs_tools\":false}"},
        answer
    ]})
}

fn busy(kind: &str) -> Value {
    json!({"kind": kind, "status": 503, "body": BUSY_BODY})
}

/// A turn the gateway met with its busy answer is not told that her model cannot be reached: the card
/// is named, and a few minutes is the wait. Her own picture reader holds nothing here, so it is the
/// other job. Every turn path says it: the plan, the reply and the tools loop.
#[tokio::test]
async fn a_busy_card_is_said_as_the_card_and_not_as_an_unreachable_model() {
    let reach_en = "I can't reach my model right now. Try again in a little while.";
    let h = harness(
        script(json!({"default": {"status": 503, "body": BUSY_BODY}})),
        |c| c.model_busy_wait = Duration::ZERO,
    )
    .await;
    let data = h.chat(EN).await;
    let reply = data["reply"].as_str().unwrap_or_default();
    assert_eq!(reply, CARD_EN, "{data}");
    assert_ne!(reply, reach_en, "the class sentence hid the taken card");
    says_nothing_of_the_provider(reply);
    assert!(!reply.contains("GPU"), "the gateway's own words: {reply}");

    let h = harness(
        script(json!({"default": {"status": 503, "body": BUSY_BODY}})),
        |c| c.model_busy_wait = Duration::ZERO,
    )
    .await;
    let danish = h.chat(DA).await;
    assert_eq!(
        danish["reply"].as_str().unwrap_or_default(),
        CARD_DA,
        "{danish}"
    );

    // The tools loop, with the same answer from every call.
    let tools = reply_with(
        EN,
        json!({"default": {"status": 503, "body": BUSY_BODY}}),
        |c| {
            c.planner = PlannerMode::Tools;
            c.model_busy_wait = Duration::ZERO;
        },
    )
    .await;
    assert_eq!(tools, CARD_EN);
}

/// The share that carries his note says both: the card, and that the instruction did not run.
#[tokio::test]
async fn a_busy_share_with_a_note_says_that_the_instruction_did_not_run() {
    let done = busy_shared(
        busy_turn(busy("agent")),
        "share-busy-note",
        "put this in my notes and remind me tonight",
    )
    .await;
    assert_eq!(done["status"], "error", "{done}");
    let reply = done["reply"].as_str().unwrap_or_default();
    assert_eq!(reply, format!("{CARD_EN} {NOT_RUN_EN}"), "{done}");
    assert!(!reply.contains("GPU"), "the gateway's own words: {reply}");

    let danish = busy_shared(
        busy_turn(busy("agent")),
        "share-busy-da",
        "giv mig en påmindelse om den i morgen",
    )
    .await;
    assert_eq!(
        danish["reply"].as_str().unwrap_or_default(),
        format!("{CARD_DA} {NOT_RUN_DA}"),
        "{danish}"
    );
}

/// A bare file carries no instruction of his, so none is said about one: the card sentence alone.
#[tokio::test]
async fn a_busy_share_without_a_note_says_only_the_card() {
    let done = busy_shared(busy_turn(busy("agent")), "share-busy-bare", "").await;
    assert_eq!(done["status"], "error", "{done}");
    assert_eq!(done["reply"], CARD_EN, "{done}");
    let blank = busy_shared(busy_turn(busy("agent")), "share-busy-blank", "   ").await;
    assert_eq!(blank["reply"], CARD_EN, "{blank}");
}

/// Every other failure keeps today's words: a plain 503 — the account's own body, no card named — is
/// still the reach sentence, with his note on the share and without it, and says nothing about an
/// instruction. The busy answer of another status is a plain failure of that class too.
#[tokio::test]
async fn a_plain_503_and_a_busy_noteless_share_keep_todays_words() {
    let reach_en = "I can't reach my model right now. Try again in a little while.";
    let with_note = busy_shared(
        share_turn(refusal("agent", 503)),
        "share-plain-503-note",
        "what is this?",
    )
    .await;
    assert_eq!(with_note["reply"], reach_en, "{with_note}");
    assert!(!with_note["reply"].as_str().unwrap().contains(NOT_RUN_EN));
    let bare = busy_shared(
        share_turn(refusal("agent", 503)),
        "share-plain-503-bare",
        "",
    )
    .await;
    assert_eq!(bare["reply"], reach_en, "{bare}");
    // The limit sentence is the limit sentence, even with the gateway's busy words under it.
    let limit = busy_shared(
        busy_turn(json!({"kind": "agent", "status": 429, "body": BUSY_BODY})),
        "share-429-busy-body",
        "remind me about this",
    )
    .await;
    assert_eq!(
        limit["reply"], "My model is over its limit right now. Try again in a little while.",
        "{limit}"
    );
    let plain_chat = reply_with(EN, json!({"default": {"status": 503, "body": BODY}}), |c| {
        c.model_busy_wait = Duration::ZERO;
    })
    .await;
    assert_eq!(plain_chat, reach_en);
}
