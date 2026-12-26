//! TC-C038, finding 13: the provider the owner ships with — `LUCINA_MODEL_PROVIDER` unset, so `qoder` —
//! end to end over the real chat route. The free CLI answers the turn, the paid provider that has a key
//! here is never asked, and the turn's tier reaches the CLI that the turn makes (findings 3 and 4).
//!
//! The JEV part of this binary needs its own file for the same reason `device_jev.rs` and `parcels.rs` do:
//! `lucina_jev::shared()` reads its settings from the environment once, on its first use.

mod common;

use common::{harness, script};
use lucina_server::{Config, ModelProvider, PlannerMode};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt as _;
use std::time::Duration;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The stand-in Jev of this binary, on a thread that outlives every test in it (the shape of
/// `tests/parcels.rs:165`): it answers the turn's five questions in one verdict and calls a turn hard when
/// the owner's message says so. The handle it gives back is the record of what it was asked — a
/// `MockServer` cannot be moved out of the runtime that owns it.
fn jev_stub() -> std::sync::Arc<std::sync::Mutex<Vec<Value>>> {
    static STUB: std::sync::OnceLock<std::sync::Arc<std::sync::Mutex<Vec<Value>>>> =
        std::sync::OnceLock::new();
    STUB.get_or_init(|| {
        let asked: std::sync::Arc<std::sync::Mutex<Vec<Value>>> = Default::default();
        let (gone, came) = std::sync::mpsc::channel::<String>();
        let recorded = asked.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("a runtime for the stand-in Jev");
            rt.block_on(async move {
                let server = MockServer::start().await;
                Mock::given(wiremock::matchers::any())
                    .respond_with(JevByMessage { seen: recorded })
                    .mount(&server)
                    .await;
                let _ = gone.send(server.uri());
                std::future::pending::<()>().await;
            });
        });
        let uri = came.recv().expect("the stand-in Jev came up");
        std::env::set_var("JEV_API_KEY", "test-key");
        std::env::set_var("LUCINA_JEV", "on");
        std::env::set_var("LUCINA_JEV_URL", format!("{uri}/v1/systemone"));
        // Hermetic against this machine: the tier question is asked, and a `hard` answer means what the
        // shipped default says it means, or these two turns would run on one lane by someone else's setting.
        std::env::set_var("LUCINA_JEV_DIFFICULTY", "on");
        std::env::set_var("LUCINA_JEV_HARD_MIN", "0.7");
        assert!(
            lucina_jev::shared().available(),
            "the stand-in Jev answers, and the client of the binary is pointed at it"
        );
        asked
    })
    .clone()
}

struct JevByMessage {
    seen: std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
}

impl Respond for JevByMessage {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        self.seen.lock().unwrap().push(body.clone());
        let hard = body["state"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("granite");
        let difficulty = if hard { "hard" } else { "standard" };
        ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-1.14.0",
            "usage": {"input_tokens": 100, "output_tokens": 10},
            "answers": {
                "intent": {"type": "choice", "choice": "chat", "confidence": 0.95,
                           "probabilities": {"chat": 0.95, "unknown": 0.05}},
                "scope": {"type": "choice", "choice": "all", "confidence": 0.9,
                          "probabilities": {"all": 0.9, "today": 0.1}},
                "needs_memory": {"type": "noul", "noul": 0.1},
                "needs_tools": {"type": "noul", "noul": 0.1},
                "difficulty": {"type": "choice", "choice": difficulty, "confidence": 0.95,
                               "probabilities": {"hard": 0.95, "standard": 0.05}},
            }
        }))
    }
}

/// The `qodercli` of this binary. It answers with the lane it was asked to run on (`-m`), so the turn's own
/// reply says which lane the turn got — and it writes the same pair to `lanes.log` for the calls nobody
/// answers with. The two unusual lane names make either record unambiguous.
fn recording_cli(dir: &std::path::Path) -> std::path::PathBuf {
    let bin = dir.join("qodercli");
    let log = dir.join("lanes.log");
    let script = r#"#!/bin/sh
cat >/dev/null
model=unknown
while [ $# -gt 0 ]; do
    [ "$1" = "-m" ] && model="$2"
    shift
done
echo "$model" >> '@LOG@'
echo "{\"result\":\"lane-is-$model\",\"is_error\":false,\"total_credits\":0}"
"#
    .replace("@LOG@", &log.display().to_string());
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// The harness with the shipped default provider: `qoder` answers, the paid DeepSeek is configured with a
/// key and a server of its own — reachable, and never to be reached. With the temp dir its stand-in CLI
/// logged into, kept alive by the `TempDir` the caller holds.
async fn free_default() -> (
    common::H,
    std::path::PathBuf,
    tempfile::TempDir,
    std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
) {
    free_default_with(|_| {}).await
}

/// [`free_default`] with one more change to the config, for the turn that runs a different way.
async fn free_default_with(
    extra: impl FnOnce(&mut Config),
) -> (
    common::H,
    std::path::PathBuf,
    tempfile::TempDir,
    std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
) {
    let asked = jev_stub();
    let dir = tempfile::tempdir().unwrap();
    let cli = recording_cli(dir.path());
    let lanes_at = dir.path().to_path_buf();
    let h = harness(
        script(json!({"default": {"content": "dalla chiave pagata"}})),
        move |c: &mut Config| {
            c.model_provider = ModelProvider::Qoder;
            c.qoder.enabled = true;
            c.qoder.bin = cli;
            c.qoder.cwd = lanes_at.clone();
            // Hermetic against this machine's own environment: no pin and no lane file, which would outrank
            // the tier (`qoder.rs::resolve_model`), and a hard lane with a name of its own so the two tiers
            // of turn are told apart by what the CLI was asked for.
            c.qoder.model = None;
            c.qoder.model_file = None;
            c.qoder.hard_model = "granite-lane".into();
            // The tier's lane is a lane the owner said costs nothing (finding N4); the point of this fixture
            // is which lane a tier picks, not what an unlisted name would be refused for.
            c.qoder.free_models = vec!["granite-lane".into()];
            c.qoder.timeout = Duration::from_secs(90);
            c.qoder.hard_timeout = Duration::from_secs(180);
            c.turn_deadline = Duration::from_secs(90);
            extra(c);
        },
    )
    .await;
    (h, dir.path().to_path_buf(), dir, asked)
}

/// The lanes this binary's stand-in CLI was asked for, newest calls included as they came.
fn lanes(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("lanes.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Findings 13 and 5, on the route an owner's message really takes: the free CLI answers the turn, the paid
/// provider that has a key here is not asked at all, and JEV is asked once — the difficulty question riding
/// on the intent request, on the same state and nothing more.
#[tokio::test]
async fn the_shipped_default_answers_from_the_cli_and_asks_jev_once() {
    let (h, at, _dir, asked) = free_default().await;
    assert_eq!(h.state.turn_model, "efficient");
    assert_eq!(h.state.turn_hard_model.as_deref(), Some("granite-lane"));

    let d = h.chat("zeph solo quay").await;
    assert!(
        !d["reply"].as_str().unwrap_or_default().is_empty(),
        "the owner always gets words: {d}"
    );
    assert_ne!(d["reply"], "dalla chiave pagata", "{d}");
    assert!(
        d["reply"]
            .as_str()
            .unwrap_or_default()
            .contains("efficient"),
        "the turn's own answer does not say it ran on the free lane: {d}"
    );

    // This turn's own requests: the stand-in Jev of the binary records what every test in it asked, and the
    // tests run side by side. Counted by the question they carry, since a JEV call of another purpose is
    // not this finding's subject.
    let mine: Vec<Value> = {
        let all = asked.lock().unwrap();
        all.iter()
            .filter(|b| b["state"]["message"].as_str().unwrap_or_default() == "zeph solo quay")
            .cloned()
            .collect()
    };
    let intent_calls: Vec<&Value> = mine
        .iter()
        .filter(|b| b["questions"]["intent"].is_object())
        .collect();
    assert_eq!(
        intent_calls.len(),
        1,
        "the turn made one intent request, not one for the intent and one for the tier: {mine:#?}"
    );
    assert!(
        intent_calls[0]["questions"]["difficulty"].is_object(),
        "the one intent request carried the difficulty question too: {mine:#?}"
    );
    let difficulty_alone: Vec<&Value> = mine
        .iter()
        .filter(|b| {
            b["questions"]["difficulty"].is_object() && !b["questions"]["intent"].is_object()
        })
        .collect();
    assert!(
        difficulty_alone.is_empty(),
        "a request was made for the tier by itself: {mine:#?}"
    );
    let body = intent_calls[0];
    // Sorted, because the request keeps the order the questions were asked in (`intent_questions`'s), and
    // which of the five came first is not this finding's subject — that all five are in one body is.
    let mut asked: Vec<String> = body["questions"].as_object().unwrap().keys().cloned().collect();
    asked.sort();
    assert_eq!(
        asked,
        ["difficulty", "intent", "needs_memory", "needs_tools", "scope"],
        "one request carrying the five questions of the turn's intent call: {body}"
    );
    assert_eq!(body["state"]["message"], "zeph solo quay");
    let keys: Vec<String> = body["state"].as_object().unwrap().keys().cloned().collect();
    assert!(
        keys.iter().all(|k| matches!(
            k.as_str(),
            "message" | "platform" | "recent_turns" | "user" | "device" | "device_connected"
        )),
        "the tier question brought state of its own: {keys:?}"
    );

    assert!(
        h.fake.requests().is_empty(),
        "the paid provider answered a turn under the default provider"
    );
    let seen = lanes(&at);
    assert!(
        seen.iter().any(|l| l == "efficient"),
        "the CLI never ran: {seen:?}"
    );
    assert!(
        seen.iter().all(|l| l == "efficient"),
        "a turn of its own ran the standard question on another lane: {seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|l| l == "ultimate" || l == "performance" || l == "auto"),
        "a lane that costs credits ran: {seen:?}"
    );
}

/// Findings 3 and 4 end to end: two turns in flight at once, JEV calling one of them hard, and each turn
/// keeps its own lane — the tier is the turn's, not the client's, and the hard one is the only turn that
/// gets the longer budget.
#[tokio::test]
async fn two_turns_at_once_keep_their_own_lane() {
    let (h, at, _dir, _asked) = free_default().await;
    let say = |message: &'static str, session: &'static str| {
        let h = &h;
        async move {
            let (s, b) = h
                .post(
                    "/chat",
                    json!({"message": message, "sessionId": session, "channel": "ios"}),
                )
                .await;
            assert_eq!(s, 200, "{b}");
            b["data"]["reply"].as_str().unwrap_or_default().to_owned()
        }
    };
    // Both turns answer on their own lane, so each reply is the proof of the lane that turn ran on; a tier
    // stored on the shared client would say the other one's name here (`lib.rs`'s `set_turn_tier`).
    let (hard, plain) = tokio::join!(
        say("zeph granite quay", "lane-hard"),
        say("zeph willow quay", "lane-plain")
    );
    assert!(
        hard.contains("granite-lane"),
        "the turn JEV called hard did not run on the hard lane: {hard:?}"
    );
    assert!(
        plain.contains("efficient"),
        "the other turn lost its lane while the hard one ran: {plain:?}"
    );

    let seen = lanes(&at);
    assert!(
        seen.iter().any(|l| l == "granite-lane") && seen.iter().any(|l| l == "efficient"),
        "both turns reached the CLI on lanes of their own: {seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|l| l == "ultimate" || l == "performance" || l == "auto"),
        "a lane that costs credits ran: {seen:?}"
    );
    assert!(h.fake.requests().is_empty());

    // And the budget that goes with the tier, from the same judgement: only a hard turn grows.
    let base = h.state.turn_deadline();
    let grown = {
        let t = lucina_llm::TurnTier::new();
        t.set(lucina_llm::Tier::Hard);
        lucina_llm::with_turn_tier(t, async { h.state.turn_deadline() }).await
    };
    let judged = {
        let t = lucina_llm::TurnTier::new();
        t.set(lucina_llm::Tier::Standard);
        lucina_llm::with_turn_tier(t, async { h.state.turn_deadline() }).await
    };
    assert_eq!(
        (base, judged),
        (h.state.cfg.turn_deadline, Duration::from_secs(90))
    );
    assert!(
        grown == Duration::from_secs(180) && grown > base,
        "hard: {grown:?}, plain: {base:?}"
    );
}

/// Finding N7: `LUCINA_PLANNER=tools` skips the routing decision, and it skipped the tier with it — a turn
/// JEV called hard on this path ran on the plain lane inside the plain budget, so its extra time and rule 4
/// were both unreachable. JEV's word decides the lane here too.
#[tokio::test]
async fn a_tools_turn_gets_the_tier_jev_gave_it() {
    let (h, at, _dir, _asked) = free_default_with(|c| c.planner = PlannerMode::Tools).await;
    let d = h.chat("zeph granite quay").await;
    assert!(
        !d["reply"].as_str().unwrap_or_default().is_empty(),
        "the owner always gets words: {d}"
    );
    let seen = lanes(&at);
    assert!(
        seen.iter().any(|l| l == "granite-lane"),
        "the tools turn of a hard judgement never left the plain lane: {d} {seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|l| l == "ultimate" || l == "performance" || l == "auto"),
        "a lane that costs credits ran: {seen:?}"
    );
    assert!(
        h.fake.requests().is_empty(),
        "the paid provider answered a tools turn"
    );
}
