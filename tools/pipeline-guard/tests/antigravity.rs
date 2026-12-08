//! The hook as Antigravity's `hooks.json` runs it: its payload names going in, its own JSON answer
//! coming out on stdout, exit 0 on every path. A command-line contract is only proven by the built
//! binary, so these tests run it (design: `agy-customizations/docs/hooks.md`).

use std::io::Write;
use std::process::Stdio;

const LUCINA: &str = "/home/nez/Projects/Lucina/SecretaryIOS";

/// A directory under the host temp dir, removed on every path, a panic included.
struct Home(std::path::PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The built binary, run with a home of its own so its state directory, its logs and the whole answer
/// are the call's to check. Returns `(stdout, stderr, exit code)`.
fn hook(args: &[&str], stdin: &str, extra: &[(&str, &str)]) -> (String, String, i32) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let n = CALLS.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("pipeline-guard-cli-{n}"));
    let _ = std::fs::remove_dir_all(&dir);
    let root = Home(dir);
    let home = root.0.join("home");
    std::fs::create_dir_all(&home).expect("a home for the state directory");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_pipeline-guard"))
        .args(args)
        .env("HOME", &home)
        .env_remove("CLAUDE_CODE_HOST_SESSION_ID")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        .env_remove("CLAUDE_PID")
        .env_remove("LUCINA_AGENT_ID")
        .env_remove("LAGENT_BYPASS")
        .envs(extra.iter().map(|(k, v)| (*k, *v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the hook is built");
    {
        let mut pipe = child.stdin.take().expect("a stdin to write to");
        pipe.write_all(stdin.as_bytes())
            .expect("the payload reaches");
    }
    let out = child.wait_with_output().expect("the hook exits");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

/// The shape Antigravity sends its shell calls in.
fn run_command(command: &str, cwd: &str) -> serde_json::Value {
    serde_json::json!({
        "toolCall": {"id": "call-1", "name": "run_command", "args": {"CommandLine": command}},
        "conversationId": "conv_9f2a",
        "workspacePaths": [cwd],
        "cwd": cwd,
        "hookEventName": "PreToolUse",
    })
}

/// Whether the payload carries Antigravity's own names, which is what the hook detects without the
/// flag: a `conversationId` alone is not a shape, and JSON that cannot be read has none at all.
fn camelcase(stdin: &str) -> bool {
    stdin.starts_with('{') && (stdin.contains("toolCall") || stdin.contains("hookEventName"))
}

/// One answer line, exactly as the hook's reader parses it.
fn answer(stdout: &str) -> serde_json::Value {
    assert_eq!(stdout.lines().count(), 1, "{stdout:?}");
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{stdout:?} is not json: {e}"))
}

#[test]
fn a_denied_run_command_comes_back_as_an_antigravity_deny() {
    let (stdout, stderr, code) = hook(
        &["--antigravity"],
        &run_command("git push origin HEAD:main", LUCINA).to_string(),
        &[],
    );
    assert_eq!((code, stderr.as_str()), (0, ""));
    let out = answer(&stdout);
    assert_eq!(out["decision"], serde_json::json!("deny"), "{out}");
    let reason = out["reason"].as_str().unwrap_or_default();
    assert!(reason.starts_with("pipeline-guard: "), "{reason}");
    assert!(reason.contains("merge queue"), "{reason}");
    // The flag is not what makes the answer: a camelCase payload is read the same way without it.
    let (quiet, ..) = hook(
        &[],
        &run_command("git push origin HEAD:main", LUCINA).to_string(),
        &[],
    );
    assert_eq!(answer(&quiet), out, "detected without the flag");
}

#[test]
fn everything_the_rules_allow_is_answered_allow() {
    for (name, stdin) in [
        ("build", run_command("cargo test", LUCINA).to_string()),
        (
            "branch",
            run_command("git push origin my-branch", LUCINA).to_string(),
        ),
        ("safe", run_command("ls -la", LUCINA).to_string()),
        // A call that runs no command, and a call whose command is missing.
        (
            "write_file",
            serde_json::json!({
                "toolCall": {"name": "write_file", "args": {"Path": format!("{LUCINA}/x.rs")}},
                "conversationId": "conv_9f2a", "cwd": LUCINA, "hookEventName": "PreToolUse",
            })
            .to_string(),
        ),
        (
            "no-args",
            serde_json::json!({"toolCall": {"name": "run_command"}, "conversationId": "conv_9f2a"})
                .to_string(),
        ),
        // Nothing to judge: empty, unreadable, and not a payload at all.
        ("empty", String::new()),
        ("broken", "{bad".to_string()),
        ("not-json", "ls -la | grep git".to_string()),
        (
            "not-an-object",
            serde_json::json!([{"toolCall": {"name": "run_command"}}]).to_string(),
        ),
    ] {
        let (stdout, stderr, code) = hook(&["--antigravity"], &stdin, &[]);
        assert_eq!(code, 0, "{name}: {stderr}");
        assert_eq!(
            answer(&stdout),
            serde_json::json!({"decision": "allow"}),
            "{name} -> {stdout:?}"
        );
        // Detected without the flag too, when the payload is Antigravity's own object shape.
        if camelcase(&stdin) {
            let (auto, err, auto_code) = hook(&[], &stdin, &[]);
            assert_eq!(auto_code, 0, "{name}: {err}");
            assert_eq!(
                answer(&auto),
                serde_json::json!({"decision": "allow"}),
                "{name} detected"
            );
        }
    }
}

#[test]
fn an_empty_cwd_is_judged_in_the_workspace_it_names() {
    // `git merge main` is only a rule against a main checkout, so an empty cwd used to be a way past it.
    let blank = serde_json::json!({
        "toolCall": {"name": "run_command", "args": {"CommandLine": "git merge main"}},
        "conversationId": "conv_9f2a",
        "workspacePaths": [LUCINA, "/home/nez/Projects/Other"],
        "cwd": "",
        "hookEventName": "PreToolUse",
    });
    let (stdout, stderr, code) = hook(&["--antigravity"], &blank.to_string(), &[]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        answer(&stdout)["decision"],
        serde_json::json!("deny"),
        "{stdout:?}"
    );
    // A command that is allowed anywhere stays allowed with nowhere to run.
    let nowhere = serde_json::json!({
        "toolCall": {"name": "run_command", "args": {"CommandLine": "ls -la"}},
        "conversationId": "conv_9f2a", "hookEventName": "PreToolUse",
    });
    let (stdout, ..) = hook(&["--antigravity"], &nowhere.to_string(), &[]);
    assert_eq!(
        answer(&stdout),
        serde_json::json!({"decision": "allow"}),
        "{stdout}"
    );
}

#[test]
fn a_session_hook_with_nothing_to_report_still_answers() {
    // A call that reports nothing: its name, its payload, and the environment it arrives with.
    type Case = (&'static str, String, Vec<(&'static str, &'static str)>);
    let early: Vec<Case> = vec![
        (
            "unknown event",
            serde_json::json!({"conversationId": "conv_early", "hookEventName": "Whatever"}).to_string(),
            vec![],
        ),
        (
            "no event",
            serde_json::json!({"conversationId": "conv_early"}).to_string(),
            vec![],
        ),
        ("broken json", "{bad".to_string(), vec![]),
        ("no json", String::new(), vec![]),
        (
            "no conversation",
            serde_json::json!({"hookEventName": "PreInvocation"}).to_string(),
            vec![],
        ),
        (
            "an id that is not a word",
            serde_json::json!({"conversationId": "conv 1; rm -rf /", "hookEventName": "PreInvocation"}).to_string(),
            vec![],
        ),
        (
            "an agent agentd runs",
            serde_json::json!({"conversationId": "conv_early", "hookEventName": "SessionStart"}).to_string(),
            vec![("LUCINA_AGENT_ID", "agt_1")],
        ),
    ];
    for (name, stdin, extra) in early {
        let (stdout, stderr, code) = hook(&["session-hook", "--antigravity"], &stdin, &extra);
        assert_eq!(code, 0, "{name}: {stderr}");
        assert_eq!(
            answer(&stdout),
            serde_json::json!({}),
            "{name} -> {stdout:?}"
        );
        // A camelCase payload is answered the same without the flag. JSON that cannot be read has no
        // shape to detect, so only the flag can answer it.
        if camelcase(&stdin) && extra.is_empty() {
            let (auto, err, auto_code) = hook(&["session-hook"], &stdin, &[]);
            assert_eq!(auto_code, 0, "{name}: {err}");
            assert_eq!(answer(&auto), serde_json::json!({}), "{name} detected");
        }
    }
    // Claude Code is answered by its own contract: silence where Antigravity gets `{}`.
    for stdin in [
        "{bad".to_string(),
        serde_json::json!({"session_id": "sess_early", "hook_event_name": "Whatever"}).to_string(),
    ] {
        let (stdout, stderr, code) = hook(&["session-hook"], &stdin, &[]);
        assert_eq!(
            (stdout.as_str(), stderr.as_str(), code),
            ("", "", 0),
            "{stdin}"
        );
    }
}
