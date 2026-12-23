//! `deploy/lucina-agentd/lucinacode-acp.sh` (installed as `~/.local/bin/lucinacode-acp`): it takes
//! the model agentd advertised for this provider as `--model <id>` and the reasoning effort as
//! `--effort <off|low|medium|high|max>` (or as `LUCINACODE_REASONING_EFFORT`), and sizes the run
//! from what the gateway says about that model: its measured context window, capped, with the
//! compaction buffer at the 40% the DeepSeek Harness leaves it, and the sampler settings of the
//! effort. Anything but these two pairs is an error with a usage line, an id that is not plain data
//! is refused before anything runs, and a gateway that cannot be asked leaves the base settings.
//! `oc-cli` is a stand-in that prints the environment and the arguments it was given, and the
//! gateway is the test's own loopback listener: the real Qwen gateway and the real `oc-cli` are
//! never needed.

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
    )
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

/// The gateway of the example `acp.toml`: a big model with aliases and a preference, and a small
/// one that wants no thinking.
fn models() -> String {
    json!({"object":"list","data":[
        {"id":"qwen3.8:27b-q4-72k","label":"Qwen 3.8 27B","context_window":122880,
         "input":["text"],"storage_tier":"mybook","size_gib":16.35,"default":true,
         "default_reasoning":"medium","aliases":["qwen","qwen3.8:27b-128k"]},
        {"id":"qwen3.8:27b-32k","context_window":32768,"default_reasoning":"off"}]})
    .to_string()
}

/// The sampler settings of an effort, as `OC_EXTRA_BODY`.
fn body(effort: &str) -> String {
    match effort {
        "off" => r#"{"chat_template_kwargs":{"enable_thinking":false},"reasoning_budget":0,"temperature":0.7,"top_p":0.8,"top_k":20,"min_p":0.0,"presence_penalty":1.5}"#.to_string(),
        _ => {
            let budget = match effort {
                "low" => 1024,
                "high" => 8192,
                "max" => 16384,
                _ => 4096,
            };
            format!(
                r#"{{"chat_template_kwargs":{{"enable_thinking":true,"reasoning_effort":"{effort}"}},"reasoning_budget":{budget},"temperature":1.0,"top_p":0.95,"top_k":20,"min_p":0.0,"presence_penalty":0.0}}"#
            )
        }
    }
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
fn without_a_model_it_sizes_the_run_from_the_default_model() {
    let gw = Gateway::serving(&models());
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    let r = run(home.path(), &[], Some(&gw.url));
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
    // The default model's own measured window, and the buffer DSH compacts at.
    assert_eq!(r.var("OC_CONTEXT_WINDOW").as_deref(), Some("122880"));
    assert_eq!(r.var("OC_COMPACT_BUFFER").as_deref(), Some("49152"));
    // What that model prefers, which is `medium` here.
    assert_eq!(
        r.var("OC_EXTRA_BODY").as_deref(),
        Some(body("medium").as_str())
    );
    let data = format!("{}/.local/share/lucinacode-acp", home.path().display());
    assert_eq!(r.var("OC_DATA").as_deref(), Some(data.as_str()));
}

#[test]
fn a_gateway_that_cannot_be_asked_leaves_todays_settings() {
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    // Nothing listens there: the ask fails at once.
    let r = run(home.path(), &[], Some("http://127.0.0.1:1/v1/models"));
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.args(), ["acp"]);
    assert_eq!(r.var("OC_CONTEXT_WINDOW").as_deref(), Some("81920"));
    assert_eq!(r.var("OC_COMPACT_BUFFER").as_deref(), Some("32768"));
    assert_eq!(
        r.var("OC_EXTRA_BODY").as_deref(),
        Some(body("medium").as_str())
    );
    // A gateway that accepts and never answers: the script waits for its own limit and goes on.
    let gw = Gateway::silent();
    let r = run(home.path(), &["--model", "qwen3.8:27b-32k"], Some(&gw.url));
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.args(), ["acp"]);
    assert_eq!(r.var("OC_MODEL").as_deref(), Some("openai/qwen3.8:27b-32k"));
    assert_eq!(r.var("OC_CONTEXT_WINDOW").as_deref(), Some("81920"));
    assert_eq!(r.var("OC_COMPACT_BUFFER").as_deref(), Some("32768"));
}

#[test]
fn a_model_takes_its_own_window_under_its_id_or_under_an_alias() {
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    let huge = json!({"data":[{"id":"qwen-next","context_window":262144}]}).to_string();
    for (id, body, window, buffer) in [
        // Bigger than the base: the measured window is the window, and the buffer moves with it.
        ("qwen3.8:27b-q4-72k", models(), "122880", "49152"),
        // Smaller than the base: the run narrows to it, and compacts at 60% of it.
        ("qwen3.8:27b-32k", models(), "32768", "13107"),
        // The same model, asked by an alias the gateway answers it for.
        ("qwen", models(), "122880", "49152"),
        ("qwen3.8:27b-128k", models(), "122880", "49152"),
        // Past what the card holds: capped, never trusted.
        ("qwen-next", huge.clone(), "131072", "52428"),
        // The model is not in the gateway's list at all.
        ("qwen-tiny", models(), "81920", "32768"),
        // The answer is not a model list.
        (
            "qwen3.8:27b-32k",
            "not a list".to_string(),
            "81920",
            "32768",
        ),
        // A window that is not a number says nothing.
        (
            "qwen-x",
            json!({"data":[{"id":"qwen-x","context_window":"72k"}]}).to_string(),
            "81920",
            "32768",
        ),
        // An id with a space in it is plain data, and it is not in this list.
        ("qwen max 32b", models(), "81920", "32768"),
    ] {
        let gw = Gateway::serving(&body);
        let r = run(home.path(), &["--model", id], Some(&gw.url));
        assert_eq!(r.code, 0, "{id}: {}", r.stderr);
        let openai = format!("openai/{id}");
        assert_eq!(r.var("OC_MODEL").as_deref(), Some(openai.as_str()), "{id}");
        assert_eq!(r.var("OC_CONTEXT_WINDOW").as_deref(), Some(window), "{id}");
        assert_eq!(r.var("OC_COMPACT_BUFFER").as_deref(), Some(buffer), "{id}");
        // The other settings are the script's own.
        assert_eq!(
            r.var("OC_BASE_URL").as_deref(),
            Some("http://127.0.0.1:11436/v1"),
            "{id}"
        );
    }
}

#[test]
fn the_effort_of_the_run_is_the_effort_of_the_turn() {
    let gw = Gateway::serving(&models());
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    for effort in ["off", "low", "medium", "high", "max"] {
        let r = run_with(
            home.path(),
            &["--model", "qwen3.8:27b-q4-72k", "--effort", effort],
            &[("LUCINACODE_MODELS_URL", gw.url.clone())],
        );
        assert_eq!(r.code, 0, "{effort}: {}", r.stderr);
        assert_eq!(r.args(), ["acp"]);
        assert_eq!(
            r.var("OC_EXTRA_BODY").as_deref(),
            Some(body(effort).as_str()),
            "{effort}"
        );
    }
    // What the model prefers, when nothing was asked of the effort.
    let r = run(home.path(), &["--model", "qwen3.8:27b-32k"], Some(&gw.url));
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        r.var("OC_EXTRA_BODY").as_deref(),
        Some(body("off").as_str())
    );
}

#[test]
fn the_command_line_names_the_effort_over_the_environment_and_the_gateway() {
    let gw = Gateway::serving(&models()); // prefers `medium` for this model
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    let asked = |args: &[&str], effort: &str| {
        let mut env = vec![("LUCINACODE_MODELS_URL", gw.url.clone())];
        if !effort.is_empty() {
            env.push(("LUCINACODE_REASONING_EFFORT", effort.to_string()));
        }
        let r = run_with(home.path(), args, &env);
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
        r
    };
    // The environment, which is how agentd hands a run's choice over when the command line says
    // nothing.
    let r = asked(&["--model", "qwen3.8:27b-q4-72k"], "high");
    assert_eq!(
        r.var("OC_EXTRA_BODY").as_deref(),
        Some(body("high").as_str())
    );
    // `--effort` over the environment.
    let r = asked(
        &["--model", "qwen3.8:27b-q4-72k", "--effort", "low"],
        "high",
    );
    assert_eq!(
        r.var("OC_EXTRA_BODY").as_deref(),
        Some(body("low").as_str())
    );
    // The environment over what the gateway prefers (`off` for this model).
    let r = asked(&["--model", "qwen3.8:27b-32k"], "max");
    assert_eq!(
        r.var("OC_EXTRA_BODY").as_deref(),
        Some(body("max").as_str())
    );
    // And a gateway that says nothing about the effort leaves `medium`.
    let quiet = Gateway::serving(&json!({"data":[{"id":"a","context_window":65536}]}).to_string());
    let r = run(home.path(), &["--model", "a"], Some(&quiet.url));
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        r.var("OC_EXTRA_BODY").as_deref(),
        Some(body("medium").as_str())
    );
}

#[test]
fn a_cli_effort_outside_the_five_is_refused() {
    let gw = Gateway::serving(&models());
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    // `--effort` is the operator's own ask: only the five have a sampler setting, so any other word
    // — a clean one or a shell metacharacter — is refused before anything runs.
    for bad in [
        "ultra",
        "xhigh",
        "MEDIUM",
        "medium; rm -rf /",
        "--high",
        "4096",
        "high ",
        "$(echo low)",
    ] {
        let r = run_with(
            home.path(),
            &["--model", "qwen3.8:27b-q4-72k", "--effort", bad],
            &[("LUCINACODE_MODELS_URL", gw.url.clone())],
        );
        assert_ne!(r.code, 0, "--effort {bad:?} was accepted");
        assert!(
            r.stderr.contains("effort"),
            "--effort {bad:?}: {}",
            r.stderr.replace('\n', " ")
        );
        assert!(
            r.args().is_empty(),
            "--effort {bad:?} reached oc-cli: {}",
            r.stdout
        );
    }
}

#[test]
fn an_environment_effort_falls_back_when_it_is_not_one_of_the_five() {
    // A run hands its effort over through LUCINACODE_REASONING_EFFORT. A clean token the script has
    // no sampler for — a `xhigh` rewound or handed off from Claude, say — is a scale, not a mistake:
    // it is warned about and dropped, and the hand-off still launches on the gateway's own preference.
    // A value that is not plain text never came from a curated scale, so it is refused outright.
    let gw = Gateway::serving(&models()); // prefers `medium` for this model
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    for clean in ["ultra", "xhigh", "MEDIUM", "--high", "4096"] {
        let r = run_with(
            home.path(),
            &["--model", "qwen3.8:27b-q4-72k"],
            &[
                ("LUCINACODE_MODELS_URL", gw.url.clone()),
                ("LUCINACODE_REASONING_EFFORT", clean.to_string()),
            ],
        );
        assert_eq!(r.code, 0, "env {clean:?} crashed the launch: {}", r.stderr);
        assert!(
            r.stderr.contains("ignoring"),
            "env {clean:?}: {}",
            r.stderr.replace('\n', " ")
        );
        // The run starts, on the gateway's preference (`medium`).
        assert_eq!(r.args(), ["acp"], "env {clean:?}");
        assert_eq!(
            r.var("OC_EXTRA_BODY").as_deref(),
            Some(body("medium").as_str()),
            "env {clean:?}"
        );
    }
    for not_data in ["medium; rm -rf /", "high ", "$(echo low)", "a\nb"] {
        let r = run_with(
            home.path(),
            &["--model", "qwen3.8:27b-q4-72k"],
            &[
                ("LUCINACODE_MODELS_URL", gw.url.clone()),
                ("LUCINACODE_REASONING_EFFORT", not_data.to_string()),
            ],
        );
        assert_ne!(r.code, 0, "env {not_data:?} was accepted");
        assert!(
            r.stderr.contains("effort"),
            "env {not_data:?}: {}",
            r.stderr.replace('\n', " ")
        );
        assert!(
            r.args().is_empty(),
            "env {not_data:?} reached oc-cli: {}",
            r.stdout
        );
    }
    // A clean token the script does have a sampler for is kept, and one stated on the command line
    // still wins over the environment.
    let r = run_with(
        home.path(),
        &["--model", "qwen3.8:27b-q4-72k"],
        &[
            ("LUCINACODE_MODELS_URL", gw.url.clone()),
            ("LUCINACODE_REASONING_EFFORT", "high".to_string()),
        ],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        r.var("OC_EXTRA_BODY").as_deref(),
        Some(body("high").as_str())
    );
    let r = run_with(
        home.path(),
        &["--model", "qwen3.8:27b-q4-72k", "--effort", "low"],
        &[
            ("LUCINACODE_MODELS_URL", gw.url.clone()),
            ("LUCINACODE_REASONING_EFFORT", "xhigh".to_string()),
        ],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        r.var("OC_EXTRA_BODY").as_deref(),
        Some(body("low").as_str())
    );
    // A preference the gateway itself states badly is not the operator's mistake: it is ignored,
    // and the turn runs on `medium`.
    let odd = Gateway::serving(
        &json!({"data":[{"id":"a","context_window":65536,"default_reasoning":"sideways"}]})
            .to_string(),
    );
    let r = run(home.path(), &["--model", "a"], Some(&odd.url));
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        r.var("OC_EXTRA_BODY").as_deref(),
        Some(body("medium").as_str())
    );
    assert_eq!(r.var("OC_CONTEXT_WINDOW").as_deref(), Some("65536"));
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
        vec!["--effort"],
        vec!["--effort=high"],
        vec!["-e", "high"],
        vec!["--model", "qwen3.8:27b-32k", "--effort", "high", "extra"],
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
fn a_loopback_authority_smuggled_behind_user_info_is_not_asked() {
    // A run sets LUCINACODE_MODELS_URL through its environment. `user@` userinfo smuggles a real host
    // behind a name that merely starts with a loopback form: the loose prefix match that used to be
    // here let `http://127.0.0.1:80@evil.test/...` curl `evil.test`. The authority is now parsed, so
    // any `@` (a query, a fragment, whitespace included) is refused, and the gateway is never asked.
    let gw = Gateway::serving(&models());
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    // The gateway's own host:port, and the same host:port smuggled behind a loopback user info.
    let at = gw
        .url
        .trim_start_matches("http://127.0.0.1:")
        .trim_end_matches("/v1/models")
        .to_string();
    for url in [
        format!("http://localhost:80@127.0.0.1:{at}/v1/models"),
        "http://127.0.0.1:80@evil.test/v1/models".to_string(),
        format!("http://127.0.0.1:{at}?x=y/v1/models"),
    ] {
        let r = run(home.path(), &["--model", "qwen3.8:27b-32k"], Some(&url));
        assert_eq!(r.code, 0, "{url}: {}", r.stderr);
        assert!(
            r.stderr.contains("only this machine"),
            "{url}: {}",
            r.stderr.replace('\n', " ")
        );
        // The base settings stand, and the run still starts.
        assert_eq!(
            r.var("OC_CONTEXT_WINDOW").as_deref(),
            Some("81920"),
            "{url}"
        );
        assert_eq!(r.args(), ["acp"], "{url}");
    }
    // The gateway on the loopback port was never contacted: a user-info URL is refused before any ask.
    assert_eq!(
        gw.requests(),
        Vec::<String>::new(),
        "the gateway was asked despite the user info"
    );
}

#[test]
fn a_window_that_is_not_a_plain_number_falls_back() {
    // A gateway that reports a window with a leading zero (`08`, `010`) or one smaller than a real
    // context window (`512`) falls back to the base (81,920). A leading zero is not a number to `test`:
    // dash reads `08` as an invalid octal and dies with `Illegal number: 08`, which the digit and
    // floor guards here keep away from the comparison.
    let home = tempfile::tempdir().unwrap();
    stand_in(home.path());
    for bad in ["08", "010", "512"] {
        let list = json!({"data":[{"id":"m","context_window":bad}]}).to_string();
        let gw = Gateway::serving(&list);
        let r = run(home.path(), &["--model", "m"], Some(&gw.url));
        assert_eq!(r.code, 0, "{bad}: {}", r.stderr);
        assert!(
            !r.stderr.contains("Illegal number"),
            "{bad}: {}",
            r.stderr.replace('\n', " ")
        );
        assert_eq!(
            r.var("OC_CONTEXT_WINDOW").as_deref(),
            Some("81920"),
            "{bad}"
        );
        assert_eq!(
            r.var("OC_COMPACT_BUFFER").as_deref(),
            Some("32768"),
            "{bad}"
        );
    }
    // A plain, large-enough window is still taken at its word (and capped).
    let ok = json!({"data":[{"id":"m","context_window":65536}]}).to_string();
    let gw = Gateway::serving(&ok);
    let r = run(home.path(), &["--model", "m"], Some(&gw.url));
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.var("OC_CONTEXT_WINDOW").as_deref(), Some("65536"));
}

#[test]
fn the_script_asks_its_gateway_and_not_a_proxy_from_the_environment() {
    // The gateway answers 32,768 for this model; a proxy in front of it would answer 128. With
    // every proxy variable of every spelling pointing at the decoy, the ask still lands on the
    // gateway, and it lands once: the window and the effort come out of the same answer.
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
