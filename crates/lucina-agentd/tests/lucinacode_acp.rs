//! `deploy/lucina-agentd/lucinacode-acp.sh` (installed as `~/.local/bin/lucinacode-acp`): it
//! takes the model agentd advertised for this provider as `--model <id>`, and when the gateway
//! gives that model a smaller context window than the script's own, it shrinks the window and the
//! compaction buffer with it. Anything but `--model <id>` is an error with a usage line, an id
//! that is not plain data is refused before anything runs, and a gateway that cannot be asked
//! leaves today's settings. `oc-cli` is a stand-in that prints the environment and the arguments
//! it was given, and the gateway is the test's own loopback listener: the real Qwen gateway and
//! the real `oc-cli` are never needed.

mod common;

#[path = "support/models_gateway.rs"]
mod gateway;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::write_exec;
use gateway::Gateway;
use serde_json::json;

fn script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy/lucina-agentd/lucinacode-acp.sh")
}

/// `~/.local/bin/oc-cli`: it reports how it was called instead of running a model.
fn stand_in(home: &Path) {
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    write_exec(
        &bin.join("oc-cli"),
        "#!/bin/sh\nfor a in \"$@\"; do printf 'ARG=%s\\n' \"$a\"; done\nenv\n",
    );
}

struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn var(&self, name: &str) -> Option<String> {
        let prefix = format!("{name}=");
        self.stdout
            .lines()
            .rev()
            .find(|l| l.starts_with(&prefix))
            .map(|l| l[prefix.len()..].to_string())
    }

    /// The arguments `oc-cli` was started with (empty: it never ran).
    fn args(&self) -> Vec<String> {
        self.stdout
            .lines()
            .filter_map(|l| l.strip_prefix("ARG=").map(str::to_string))
            .collect()
    }
}

/// One run of the script, in a home of its own with only `sh`, `curl` and `jq` around it.
fn run(home: &Path, args: &[&str], models_url: Option<&str>) -> Ran {
    let env: Vec<(&str, String)> = models_url
        .into_iter()
        .map(|u| ("LUCINACODE_MODELS_URL", u.to_string()))
        .collect();
    run_with(home, args, &env)
}

/// The same, on top of these variables: how a run's `env`, or a shell with a proxy in it, reaches
/// the script.
fn run_with(home: &Path, args: &[&str], env: &[(&str, String)]) -> Ran {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg(script())
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env(
            "PATH",
            format!("{}/.local/bin:/usr/local/bin:/usr/bin:/bin", home.display()),
        )
        .envs(env.iter().map(|(k, v)| (*k, v.clone())));
    let out = cmd.output().expect("run the start script");
    Ran {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

/// The gateway of the example `acp.toml`, with a big and a small model.
fn models() -> String {
    json!({"object":"list","data":[
        {"id":"qwen3.8:27b-q4-72k","context_window":122880},
        {"id":"qwen3.8:27b-32k","context_window":32768}]})
    .to_string()
}

#[test]
fn the_script_is_plain_posix_sh() {
    let out = Command::new("/bin/sh")
        .arg("-n")
        .arg(script())
        .output()
        .expect("sh -n");
    assert!(
        out.status.success(),
        "sh -n: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn without_a_model_it_behaves_as_it_always_did() {
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    let r = run(home.path(), &[], None);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.args(), ["acp"]);
    assert_eq!(
        r.var("OC_MODEL").as_deref(),
        Some("openai/qwen3.8:27b-q4-72k")
    );
    assert_eq!(
        r.var("OC_BASE_URL").as_deref(),
        Some("http://127.0.0.1:11436/v1")
    );
    assert_eq!(r.var("OC_CONTEXT_WINDOW").as_deref(), Some("81920"));
    assert_eq!(r.var("OC_COMPACT_BUFFER").as_deref(), Some("32768"));
    assert_eq!(
        r.var("OC_EXTRA_BODY").as_deref(),
        Some(
            r#"{"chat_template_kwargs":{"enable_thinking":true,"reasoning_effort":"medium"},"temperature":1.0,"top_p":0.95,"top_k":20,"min_p":0.0,"presence_penalty":0.0}"#
        )
    );
    let data = format!("{}/.local/share/lucinacode-acp", home.path().display());
    assert_eq!(r.var("OC_DATA").as_deref(), Some(data.as_str()));
}

#[test]
fn a_model_with_a_smaller_window_narrows_the_buffer_with_it() {
    let gw = Gateway::serving(&models());
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    let r = run(home.path(), &["--model", "qwen3.8:27b-32k"], Some(&gw.url));
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.args(), ["acp"]);
    assert_eq!(r.var("OC_MODEL").as_deref(), Some("openai/qwen3.8:27b-32k"));
    assert_eq!(r.var("OC_CONTEXT_WINDOW").as_deref(), Some("32768"));
    // The same share of the window as before: 32,768 of 81,920 is 40%.
    assert_eq!(r.var("OC_COMPACT_BUFFER").as_deref(), Some("13107"));
    // The other settings are the script's own.
    assert_eq!(
        r.var("OC_BASE_URL").as_deref(),
        Some("http://127.0.0.1:11436/v1")
    );
}

#[test]
fn a_model_that_needs_no_shrinking_keeps_todays_settings() {
    for (id, body) in [
        // The gateway gives it a window larger than the script's own.
        ("qwen3.8:27b-q4-72k", models()),
        // The model is not in the gateway's list at all.
        ("qwen-tiny", models()),
        // The answer is not a model list.
        ("qwen3.8:27b-32k", "not a list".to_string()),
        // An id with a space in it is plain data, and it is not in this list.
        ("qwen max 32b", models()),
    ] {
        let gw = Gateway::serving(&body);
        let home = tempfile::tempdir().unwrap();
        stand_in(home.path());
        let r = run(home.path(), &["--model", id], Some(&gw.url));
        assert_eq!(r.code, 0, "{id}: {}", r.stderr);
        let openai = format!("openai/{id}");
        assert_eq!(r.var("OC_MODEL").as_deref(), Some(openai.as_str()));
        assert_eq!(r.var("OC_CONTEXT_WINDOW").as_deref(), Some("81920"), "{id}");
        assert_eq!(r.var("OC_COMPACT_BUFFER").as_deref(), Some("32768"), "{id}");
    }
}

#[test]
fn a_gateway_that_cannot_be_asked_keeps_todays_settings() {
    // A gateway that never answers: the script waits for its own limit and goes on.
    let gw = Gateway::silent();
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    let r = run(home.path(), &["--model", "qwen3.8:27b-32k"], Some(&gw.url));
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.args(), ["acp"]);
    assert_eq!(r.var("OC_MODEL").as_deref(), Some("openai/qwen3.8:27b-32k"));
    assert_eq!(r.var("OC_CONTEXT_WINDOW").as_deref(), Some("81920"));
    assert_eq!(r.var("OC_COMPACT_BUFFER").as_deref(), Some("32768"));
}

#[test]
fn a_model_id_that_is_not_data_is_refused() {
    let gw = Gateway::serving(&models());
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    // Allowed characters, too many of them.
    let too_long = "q".repeat(129);
    for bad in [
        "qwen3.8; rm -rf /",
        "qwen`hostname`",
        "qwen$(id)",
        "qwen$HOME",
        "qwen\n3",
        "qwen*",
        "",
        too_long.as_str(),
    ] {
        let r = run(home.path(), &["--model", bad], Some(&gw.url));
        assert_ne!(r.code, 0, "{bad:?} was accepted");
        assert!(
            r.stderr.contains("model id"),
            "{bad:?}: {}",
            r.stderr.replace('\n', " ")
        );
        assert!(r.args().is_empty(), "{bad:?} reached oc-cli: {}", r.stdout);
    }
}

#[test]
fn any_other_argument_is_an_error_with_a_usage_line() {
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    for args in [
        vec!["acp"],
        vec!["--model"],
        vec!["--model=qwen3.8:27b-32k"],
        vec!["-m", "qwen3.8:27b-32k"],
        vec!["--model", "qwen3.8:27b-32k", "extra"],
    ] {
        let r = run(home.path(), &args, None);
        assert_ne!(r.code, 0, "{args:?} was accepted");
        assert!(
            r.stderr.contains("usage: lucinacode-acp"),
            "{args:?}: {}",
            r.stderr
        );
        assert!(r.args().is_empty(), "{args:?} reached oc-cli: {}", r.stdout);
    }
}

/// A listener's address, the way a proxy is named: scheme and port, no path.
fn authority(g: &Gateway) -> String {
    g.url.trim_end_matches("/v1/models").to_string()
}

#[test]
fn a_model_url_that_is_not_this_machine_is_not_asked() {
    // A run sets LUCINACODE_MODELS_URL through its environment (`lagent run --env`, the create
    // body), so the script holds it to the forms agentd holds `models_url` to and keeps its own
    // settings when the name is anything else.
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    for url in [
        "http://169.254.169.254/latest/meta-data/",
        "http://gateway.example.com/v1/models",
        "https://127.0.0.1:11436/v1/models",
        "http://localhost.evil.test:11436/v1/models",
        "file:///etc/passwd",
        "",
    ] {
        let r = run(home.path(), &["--model", "qwen3.8:27b-32k"], Some(url));
        assert_eq!(r.code, 0, "{url}: {}", r.stderr);
        assert!(
            r.stderr.contains("only this machine"),
            "{url}: {}",
            r.stderr.replace('\n', " ")
        );
        assert_eq!(
            r.var("OC_CONTEXT_WINDOW").as_deref(),
            Some("81920"),
            "{url}"
        );
        assert_eq!(
            r.var("OC_COMPACT_BUFFER").as_deref(),
            Some("32768"),
            "{url}"
        );
        assert_eq!(r.args(), ["acp"], "{url}");
    }
    // The loopback forms still work, `localhost` among them.
    let gw = Gateway::serving(&models());
    for url in [gw.url.as_str(), "http://[::1]:11436/v1/models"] {
        let r = run(home.path(), &["--model", "qwen3.8:27b-32k"], Some(url));
        assert_eq!(r.code, 0, "{url}: {}", r.stderr);
        assert!(!r.stderr.contains("only this machine"), "{url}");
    }
    assert!(!gw.requests().is_empty(), "the gateway was never asked");
}

#[test]
fn the_script_asks_its_gateway_and_not_a_proxy_from_the_environment() {
    // The gateway answers 32,768 for this model; a proxy in front of it would answer 128. With
    // every proxy variable of every spelling pointing at the decoy, the ask still lands on the
    // gateway.
    let gw = Gateway::serving(&models());
    let proxy_answer = json!({"data":[{"id":"qwen3.8:27b-32k","context_window":128}]}).to_string();
    let decoy = Gateway::serving(&proxy_answer);
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    let at = authority(&decoy);
    let env = [
        ("LUCINACODE_MODELS_URL", gw.url.clone()),
        ("HTTP_PROXY", at.clone()),
        ("http_proxy", at.clone()),
        ("ALL_PROXY", at.clone()),
        ("all_proxy", at),
    ];
    let r = run_with(home.path(), &["--model", "qwen3.8:27b-32k"], &env);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.var("OC_CONTEXT_WINDOW").as_deref(), Some("32768"));
    assert_eq!(r.var("OC_COMPACT_BUFFER").as_deref(), Some("13107"));
    assert_eq!(
        gw.requests()
            .iter()
            .filter(|l| l.starts_with("GET /v1/models"))
            .count(),
        1,
        "gateway: {:?}",
        gw.requests()
    );
    assert_eq!(
        decoy.requests(),
        Vec::<String>::new(),
        "the proxy was asked"
    );
}
