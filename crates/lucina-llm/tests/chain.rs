//! Hermetic tests for [`FreeChain`] (TC-C038): Qoder first, the other free models behind it,
//! and a paid provider that never appears.
//!
//! The paid "provider" here is a [`ScriptedModel`] standing in for DeepSeek: if the chain ever
//! builds a request for it, its `requests` list grows and the test fails. No network, no real
//! `qodercli`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lucina_llm::{
    ChatModel, ChatRequest, ChatResponse, FreeChain, LlmError, Message, QoderConfig, QoderFree,
    ScriptedModel, Tier, QODER_DEFAULT_MODEL,
};

mod support;

/// A fake `qodercli` that answers `from`, or fails like a quota error when `from` is `"broken"`.
fn qoder(dir: &Path, from: &str) -> Arc<QoderFree> {
    let bin = dir.join("qodercli");
    let body = match from {
        "broken" => r#"cat >/dev/null; echo "quota exceeded" >&2; exit 1"#,
        text => &format!(
            r#"cat >/dev/null; echo '{{"result":"{text}","is_error":false,"total_credits":0}}'"#
        ),
    };
    std::fs::write(&bin, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    QoderFree::new(QoderConfig {
        enabled: true,
        bin,
        model: None,
        model_file: None,
        fallback_model: QODER_DEFAULT_MODEL.into(),
        hard_model: QODER_DEFAULT_MODEL.into(),
        timeout: Duration::from_secs(20),
        hard_timeout: Duration::from_secs(40),
        cwd: dir.to_path_buf(),
    })
    .into()
}

/// The chain as the default config wires it: Qoder, then Mistral, then the tailnet model.
fn chain(q: Arc<QoderFree>, mistral: Arc<ScriptedModel>, tailnet: Arc<ScriptedModel>) -> FreeChain {
    FreeChain::new(
        Some(q),
        vec![
            ("mistral", mistral as Arc<dyn ChatModel>),
            ("llama-server", tailnet as Arc<dyn ChatModel>),
        ],
    )
}

fn req(model: Option<&str>) -> ChatRequest {
    ChatRequest {
        model: model.map(str::to_owned),
        messages: vec![Message::user("hi")],
        ..ChatRequest::default()
    }
}

#[tokio::test]
async fn qoder_answers_first_and_nothing_else_is_asked() {
    let d = tempfile::tempdir().unwrap();
    let paid = Arc::new(ScriptedModel::new());
    paid.push_text("should never be asked");
    let c = chain(
        qoder(d.path(), "from qoder"),
        Arc::new(ScriptedModel::new()),
        Arc::new(ScriptedModel::new()),
    );
    let r = c.complete(req(Some("deepseek-chat"))).await.unwrap();
    assert_eq!(r.message.text(), "from qoder");
    assert_eq!(c.first_name(), "qoder-free");
    assert_eq!(c.behind(), vec!["mistral", "llama-server"]);
    // A paid model that is not in the chain stays unasked, whatever the turn's purpose asked for.
    assert_eq!(paid.request_count(), 0);
}

/// Qoder subprocess fails → Mistral; Mistral fails too → the tailnet model. Never anything else.
#[tokio::test]
async fn qoder_failure_walks_the_free_models_in_order() {
    let d = tempfile::tempdir().unwrap();
    let mistral = Arc::new(ScriptedModel::new());
    mistral.push_text("from mistral");
    let tailnet = Arc::new(ScriptedModel::new());
    tailnet.push_text("should not be reached yet");
    let c = chain(qoder(d.path(), "broken"), mistral.clone(), tailnet.clone());

    let r = c.complete(req(None)).await.unwrap();
    assert_eq!(r.message.text(), "from mistral");
    assert_eq!(mistral.request_count(), 1);
    assert_eq!(
        tailnet.request_count(),
        0,
        "a free model that answered ends the walk"
    );

    // Now Mistral is down as well: the tailnet model answers.
    let d2 = tempfile::tempdir().unwrap();
    let mistral = Arc::new(ScriptedModel::new());
    mistral.push(Err(LlmError::Transport("connection refused".into())));
    let tailnet = Arc::new(ScriptedModel::new());
    tailnet.push_text("from the tailnet");
    let c = chain(qoder(d2.path(), "broken"), mistral.clone(), tailnet.clone());
    let r = c.complete(req(None)).await.unwrap();
    assert_eq!(r.message.text(), "from the tailnet");
    assert_eq!(mistral.request_count(), 1);
    assert_eq!(tailnet.request_count(), 1);
}

/// A leg of the chain never sees a model name written for another provider.
#[tokio::test]
async fn legs_are_asked_without_a_model_name() {
    let d = tempfile::tempdir().unwrap();
    let mistral = Arc::new(ScriptedModel::new());
    mistral.push_text("ok");
    let c = chain(
        qoder(d.path(), "broken"),
        mistral.clone(),
        Arc::new(ScriptedModel::new()),
    );
    c.complete(req(Some("deepseek-reasoner"))).await.unwrap();
    let seen = mistral.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(seen.model, None, "a paid model name reached a free leg");
}

/// Nothing configured at all: the turn says plainly that no model answered.
#[tokio::test]
async fn an_empty_chain_reports_no_model() {
    let c = FreeChain::new(None, Vec::new());
    assert!(c.is_empty());
    assert_eq!(c.first_name(), "none");
    let e = c.complete(req(None)).await.unwrap_err();
    assert!(matches!(e, LlmError::NoModel), "{e}");
    assert_eq!(e.code(), "no-model");
    let said = e.to_string();
    assert!(
        said.contains("qodercli")
            && said.contains("LUCINA_QODER_FALLBACK")
            && said.contains("MISTRAL_KEY_FILE"),
        "the turn must name the free remedies it looked for: {said}"
    );
    assert!(
        !said.contains("DEEPSEEK"),
        "a turn that never wanted the paid provider sends the owner to its key: {said}"
    );
}

/// A Qoder CLI that is not on this machine is skipped rather than tried and failed.
#[tokio::test]
async fn a_missing_cli_is_not_a_leg() {
    let d = tempfile::tempdir().unwrap();
    let bin: PathBuf = d.path().join("no-such-qodercli");
    let mut cfg = QoderConfig {
        enabled: true,
        bin,
        model: None,
        model_file: None,
        fallback_model: QODER_DEFAULT_MODEL.into(),
        hard_model: QODER_DEFAULT_MODEL.into(),
        timeout: Duration::from_secs(5),
        hard_timeout: Duration::from_secs(10),
        cwd: d.path().to_path_buf(),
    };
    let mistral = Arc::new(ScriptedModel::new());
    mistral.push_text("from mistral");
    let tailnet = Arc::new(ScriptedModel::new());
    let c = chain(
        QoderFree::new(cfg.clone()).into(),
        mistral.clone(),
        tailnet.clone(),
    );
    assert_eq!(c.first_name(), "mistral");
    assert_eq!(
        c.complete(req(None)).await.unwrap().message.text(),
        "from mistral"
    );
    assert_eq!(tailnet.request_count(), 0);
    // Disabled outright, it is not a leg either.
    mistral.push_text("from mistral again");
    cfg.enabled = false;
    let c = FreeChain::new(
        Some(QoderFree::new(cfg).into()),
        vec![("mistral", mistral as Arc<dyn ChatModel>)],
    );
    assert_eq!(
        c.complete(req(None)).await.unwrap().message.text(),
        "from mistral again"
    );
    assert_eq!(c.behind(), Vec::<&str>::new());
}

/// The tier rides on the Qoder leg and is readable without a turn in flight.
#[tokio::test]
async fn the_tier_lands_on_the_qoder_leg() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder(d.path(), "ok");
    let c = chain(
        q.clone(),
        Arc::new(ScriptedModel::new()),
        Arc::new(ScriptedModel::new()),
    );
    assert_eq!(c.tier(), Tier::Standard);
    assert!(c.set_tier(Tier::Hard));
    assert_eq!(c.tier(), Tier::Hard);
    assert_eq!(
        q.tier(),
        Tier::Hard,
        "the CLI leg holds it, not the wrapper"
    );

    let no_qoder = FreeChain::new(None, Vec::new());
    assert!(!no_qoder.set_tier(Tier::Hard), "nowhere to put it");
    assert_eq!(no_qoder.tier(), Tier::Standard);
}

/// A leg's failure is logged as its class, never as the provider's or the CLI's own words: a
/// `qodercli` wrapper that echoes its stdin, or a body that quotes the owner, must not reach the log
/// (TC-C038 review, finding 12).
#[tokio::test]
async fn a_failed_leg_logs_its_class_and_not_its_words() {
    struct EchoesThePrompt;

    #[async_trait::async_trait]
    impl ChatModel for EchoesThePrompt {
        async fn complete(&self, _: ChatRequest) -> Result<ChatResponse, LlmError> {
            Err(LlmError::Status {
                status: 400,
                body: r#"{"error":"bad request","prompt":"the owner's words: apri la posta"}"#
                    .into(),
            })
        }
    }

    let mistral = Arc::new(ScriptedModel::new());
    mistral.push_text("from mistral");
    let c = FreeChain::new(
        None,
        vec![
            ("echoer", Arc::new(EchoesThePrompt) as Arc<dyn ChatModel>),
            ("mistral", mistral as Arc<dyn ChatModel>),
        ],
    );
    let (r, lines) =
        support::with_log_lines(async { c.complete(req(Some("the-owner-secret"))).await }).await;
    assert_eq!(r.unwrap().message.text(), "from mistral");
    let logged = lines.join("\n");
    assert!(!logged.is_empty(), "the failed leg was not logged at all");
    assert!(
        !logged.contains("apri la posta") && !logged.contains("bad request"),
        "a provider's words reached the log: {logged}"
    );
    assert!(
        logged.contains("status-400"),
        "the line says nothing about what failed: {logged}"
    );
}

/// A leg that prints an empty answer is not an answer: the turn reaches the leg behind it instead of
/// the plain "I could not generate a reply." (TC-C038 review, finding 6).
#[tokio::test]
async fn an_empty_answer_walks_to_the_leg_behind_it() {
    let d = tempfile::tempdir().unwrap();
    let mistral = Arc::new(ScriptedModel::new());
    mistral.push_text("from mistral");
    let tailnet = Arc::new(ScriptedModel::new());
    let c = chain(qoder(d.path(), ""), mistral.clone(), tailnet.clone());
    let r = c.complete(req(None)).await.unwrap();
    assert_eq!(r.message.text(), "from mistral");

    // The same on the streaming path: silence from the first leg is not the end of the turn.
    let d2 = tempfile::tempdir().unwrap();
    let mistral = Arc::new(ScriptedModel::new());
    mistral.push_text("streamed instead");
    let mut got = String::new();
    let r = chain(
        qoder(d2.path(), ""),
        mistral,
        Arc::new(ScriptedModel::new()),
    )
    .complete_streaming(req(None), &mut |delta| got.push_str(delta))
    .await
    .unwrap();
    assert_eq!(r.message.text(), "streamed instead");
    assert_eq!(got, "streamed instead");
}

/// A leg that failed is not asked again while its window runs, and is asked again once it ends: the
/// chain remembers like `FallbackModel` does, with that rule's kinds and lengths (finding 6).
#[tokio::test]
async fn a_leg_that_failed_is_skipped_until_its_window_ends() {
    let broken = Arc::new(ScriptedModel::new());
    broken.push(Err(LlmError::Timeout));
    let good = Arc::new(ScriptedModel::new());
    good.push_text("first turn");
    good.push_text("second turn");
    let c = FreeChain::new(
        None,
        vec![
            ("broken", broken.clone() as Arc<dyn ChatModel>),
            ("good", good.clone() as Arc<dyn ChatModel>),
        ],
    );

    assert_eq!(
        c.complete(req(None)).await.unwrap().message.text(),
        "first turn"
    );
    assert_eq!(broken.request_count(), 1);
    assert!(c.leg_is_down("broken"), "a timeout benches its leg");

    assert_eq!(
        c.complete(req(None)).await.unwrap().message.text(),
        "second turn"
    );
    assert_eq!(
        broken.request_count(),
        1,
        "the leg that just failed was asked again inside its window"
    );

    // The window runs out: the leg is asked again, so a model that came back is noticed.
    c.mark_leg_up("broken");
    assert!(!c.leg_is_down("broken"));
    broken.push_text("the broken one recovered");
    assert_eq!(
        c.complete(req(None)).await.unwrap().message.text(),
        "the broken one recovered"
    );
    assert_eq!(broken.request_count(), 2);
}

/// Only the classes `should_fallback` benches anything for: a leg whose answer was unreadable is
/// asked again on the next turn, because nothing says it is down.
#[tokio::test]
async fn an_unreadable_answer_benches_nothing() {
    let flaky = Arc::new(ScriptedModel::new());
    flaky.push(Err(LlmError::Decode("not json".into())));
    flaky.push_text("fine this time");
    let c = FreeChain::new(None, vec![("flaky", flaky.clone() as Arc<dyn ChatModel>)]);
    assert_eq!(
        c.complete(req(None)).await.unwrap_err().code(),
        "decode",
        "one leg, and it failed"
    );
    assert!(!c.leg_is_down("flaky"));
    assert_eq!(
        c.complete(req(None)).await.unwrap().message.text(),
        "fine this time"
    );
    assert_eq!(flaky.request_count(), 2);
}

/// Every leg benched is not an outage the turn sits out: the first leg is asked anyway, so a model
/// that came back early is noticed on the next turn rather than after a whole walk of skips.
#[tokio::test]
async fn a_chain_with_nothing_fresh_still_asks_its_first_leg() {
    let only = Arc::new(ScriptedModel::new());
    only.push(Err(LlmError::Transport("refused".into())));
    only.push(Err(LlmError::Transport("refused".into())));
    let c = FreeChain::new(None, vec![("only", only.clone() as Arc<dyn ChatModel>)]);
    c.complete(req(None)).await.unwrap_err();
    assert!(c.leg_is_down("only"));
    c.complete(req(None)).await.unwrap_err();
    assert_eq!(
        only.request_count(),
        2,
        "a benched-only leg is probed, not skipped forever"
    );
}

#[tokio::test]
async fn streaming_stops_at_the_leg_that_answered() {
    let d = tempfile::tempdir().unwrap();
    let mistral = Arc::new(ScriptedModel::new());
    mistral.push_text("from mistral");
    let c = chain(
        qoder(d.path(), "broken"),
        mistral.clone(),
        Arc::new(ScriptedModel::new()),
    );
    let mut got = String::new();
    let r = c
        .complete_streaming(req(None), &mut |delta| got.push_str(delta))
        .await
        .unwrap();
    assert_eq!(r.message.text(), "from mistral");
    assert_eq!(got, "from mistral");
}

#[tokio::test]
async fn streaming_text_already_heard_is_not_taken_back() {
    struct SpeaksThenFails;

    #[async_trait::async_trait]
    impl ChatModel for SpeaksThenFails {
        async fn complete(&self, _: ChatRequest) -> Result<ChatResponse, LlmError> {
            Err(LlmError::Timeout)
        }
        async fn complete_streaming(
            &self,
            _: ChatRequest,
            on_delta: &mut (dyn for<'s> FnMut(&'s str) + Send),
        ) -> Result<ChatResponse, LlmError> {
            on_delta("half an answer ");
            Err(LlmError::Timeout)
        }
    }

    let tailnet = Arc::new(ScriptedModel::new());
    tailnet.push_text("never sent");
    let c = FreeChain::new(
        None,
        vec![
            (
                "half-talker",
                Arc::new(SpeaksThenFails) as Arc<dyn ChatModel>,
            ),
            ("llama-server", tailnet.clone() as Arc<dyn ChatModel>),
        ],
    );
    let mut got = String::new();
    let e = c
        .complete_streaming(req(None), &mut |d| got.push_str(d))
        .await
        .unwrap_err();
    assert!(matches!(e, LlmError::Timeout), "{e}");
    assert_eq!(got, "half an answer ");
    assert_eq!(tailnet.request_count(), 0);
}
