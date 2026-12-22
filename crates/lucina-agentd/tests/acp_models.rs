//! What a custom agent that says where its models come from does (`acp.toml` `models_url` and
//! `default_model`): agentd advertises that gateway's list without ever waiting for it, refuses a
//! run on a model the list does not carry before anything is started, and hands the chosen model
//! to the program through `{model}` of its command line. The gateway is the test's own loopback
//! listener, and the agent is `lucina-fake-acp` behind a program that first writes down the
//! arguments it was started with.

mod common;

#[path = "support/models_gateway.rs"]
mod gateway;

use std::path::Path;
use std::time::Duration;

use lucina_agentd::provider::{Provider, SessionConfig};
use lucina_agentd::providers::acp::{AcpProvider, ModelSource};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;

use gateway::Gateway;

/// The arguments each start of the agent's program was given, newest last.
fn started(argv: &Path) -> Vec<String> {
    std::fs::read_to_string(argv)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn ids(provider: &dyn Provider) -> Vec<String> {
    provider.info().models.into_iter().map(|m| m.id).collect()
}

#[tokio::test]
async fn the_gateways_list_is_advertised_and_the_chosen_model_reaches_the_program() {
    let gw = Gateway::serving(
        &json!({"object":"list","data":[
            {"id":"qwen3.8:27b-q4-72k","context_window":122880},
            {"id":"qwen3.8:27b-32k","context_window":32768},
            {"id":"qwen3.8:27b-q4-72k"},
            {"id":"qwen3.8:27b-q4-72k; rm -rf /"}]})
        .to_string(),
    );
    let dir = tempfile::tempdir().unwrap();
    let argv = dir.path().join("argv");
    let program = dir.path().join("lucinacode-acp");
    common::write_exec(
        &program,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}'\n",
            argv.display(),
            env!("CARGO_BIN_EXE_lucina-fake-acp")
        ),
    );
    // What `custom` builds for `[agents.lucinacode]` of the example `acp.toml`.
    let provider = ModelSource::wrap(
        AcpProvider {
            id: "lucinacode".into(),
            label: "Qwen (LucinaCode)".into(),
            bin: program,
            args: ["--model", "{model}"]
                .iter()
                .map(|a| a.to_string())
                .collect(),
            default_model: Some("qwen3.8:27b-q4-72k".into()),
            client_meta: None,
            registry: None,
            stall: None,
            error_log: None,
        },
        gw.url.clone(),
    );
    // The first ask only arms the background fetch; the list appears when that answer lands. Polled
    // well past the fetch's own 2 s limit, so a loaded machine cannot make it land too late.
    let mut list = ids(provider.as_ref());
    for _ in 0..400 {
        if list.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        list = ids(provider.as_ref());
    }
    // The gateway's order, each id once, the dirty one skipped.
    assert_eq!(list, ["qwen3.8:27b-q4-72k", "qwen3.8:27b-32k"]);
    let (tx, _rx) = unbounded_channel();
    let config = |model: Option<&str>| SessionConfig {
        cwd: dir.path().display().to_string(),
        model: model.map(str::to_string),
        ..SessionConfig::default()
    };
    // A model the list does not carry: refused with the model and where the list came from, and
    // nothing was started.
    let e = provider
        .create_session(config(Some("gpt-nope")), tx.clone())
        .await
        .err()
        .expect("a model outside the list is refused")
        .to_string();
    assert!(e.contains("gpt-nope") && e.contains(&gw.url), "{e}");
    assert!(started(&argv).is_empty(), "a program was started: {e}");
    // A listed model reaches the program as `--model <id>`.
    let session = provider
        .create_session(config(Some("qwen3.8:27b-32k")), tx.clone())
        .await
        .expect("a listed model starts");
    session.close().await;
    assert_eq!(started(&argv), ["--model qwen3.8:27b-32k"]);
    // Asking for no model is the default one, there as well.
    let session = provider
        .create_session(config(None), tx.clone())
        .await
        .expect("the default model starts");
    session.close().await;
    assert_eq!(
        started(&argv).last().map(String::as_str),
        Some("--model qwen3.8:27b-q4-72k")
    );
}
