//! LA-C060 (AGENT-15): when the model provider refuses the call, the owner's chat says so in one
//! plain sentence — in the turn's language, never with the provider's own words. The fake DeepSeek
//! refuses every call of the turn (`status` in its script), as the account did on 2026-11-26.

mod common;

use std::time::Duration;

use common::{harness, script};
use lucina_llm::KeySource;
use serde_json::{json, Value};

/// What the provider wrote on 2026-11-26. None of these words belong in the owner's reply.
const BODY: &str = r#"{"error":{"message":"Insufficient Balance (request_id: 8a1b2c)","type":"insufficient_balance_error"}}"#;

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
