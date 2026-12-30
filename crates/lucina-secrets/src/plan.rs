//! A plan an agent gives Lucina, and the run that uses a Lucina secret.
//!
//! Saving and using go through Lucina secrets. A save is an owner grant into
//! the store. A use resolves the same store and places the value on one
//! child, the same way as `outbound::child_env`.
//!
//! The plan is steps, in words. It never contains the value. The tool is a
//! program and its arguments, never a shell command. The value goes into
//! that child's environment and nowhere else: not the arguments, not the
//! plan, and not the text that comes back.

use std::time::Duration;

use crate::value::SecretValue;

/// One accepted plan. The steps keep their line breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub steps: String,
}

/// Why a plan or a tool was refused. The message never contains a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanError(pub String);

/// What to find and what to run. Names and the program only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub name: String,
    pub project: String,
    pub environment: String,
    pub path: String,
    pub env_var: String,
    pub argv: Vec<String>,
}

impl Job {
    /// `secret://project/env/path#NAME`. The reference, not the value.
    pub fn reference(&self) -> String {
        let path = self.path.trim_matches('/');
        if path.is_empty() {
            format!(
                "secret://{}/{}#{}",
                self.project, self.environment, self.name
            )
        } else {
            format!(
                "secret://{}/{}/{}#{}",
                self.project, self.environment, path, self.name
            )
        }
    }

    pub fn command(&self) -> String {
        self.argv.join(" ")
    }

    /// What a local agent is told. The value is not in it.
    pub fn brief(&self, plan: &str) -> String {
        brief(&self.reference(), plan, &self.env_var, &self.argv)
    }
}

/// The exit code and the program's text, with the value removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    pub exit: i32,
    pub output: String,
}

const PLAN_CHARS: usize = 2000;
const PLAN_LINES: usize = 30;
const LINE_CHARS: usize = 240;
const RUN_ARGS: usize = 8;
const ARG_CHARS: usize = 200;
const RUN_LIMIT: Duration = Duration::from_secs(25);

const VERBS: &[&str] = &[
    "find", "run", "execute", "connect", "use", "open", "list", "read", "send", "save", "write",
    "start", "call",
];

const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "env", "sudo", "su", "ssh", "busybox",
];

/// Environment names a tool must not receive the value through.
const BLOCKED_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "SHELL",
    "IFS",
    "ENV",
    "BASH_ENV",
    "PROMPT_COMMAND",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
];

/// Accept a plan of at least two steps. A token shape, or a value Lucina
/// already knows, is refused.
pub fn check(text: &str) -> Result<Plan, PlanError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(PlanError("plan: required, the steps Lucina follows".into()));
    }
    if text.chars().count() > PLAN_CHARS {
        return Err(PlanError(format!("plan: at most {PLAN_CHARS} characters")));
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(PlanError("plan: contains control characters".into()));
    }
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() > PLAN_LINES {
        return Err(PlanError(format!("plan: at most {PLAN_LINES} lines")));
    }
    for line in &lines {
        if line.chars().count() > LINE_CHARS {
            return Err(PlanError(
                "plan: a line is longer than 240 characters".into(),
            ));
        }
        if !crate::redact::detect(line).is_empty()
            || crate::redactor().redact(line).as_ref() != *line
        {
            return Err(PlanError(
                "plan looks like it contains a secret: name the secret and the tool, never the value"
                    .into(),
            ));
        }
    }
    let steps: Vec<&str> = lines.iter().copied().filter(|l| is_step(l)).collect();
    if steps.len() < 2 {
        return Err(PlanError(
            "plan: at least two steps, each starting with \"1.\" or \"-\"".into(),
        ));
    }
    let words = steps.join(" ").to_lowercase();
    let has_verb = words
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| VERBS.contains(&w));
    if !has_verb {
        return Err(PlanError(
            "plan: one step must say what Lucina does (find, run, connect, …)".into(),
        ));
    }
    Ok(Plan {
        steps: text.to_owned(),
    })
}

fn is_step(line: &str) -> bool {
    let t = line.trim();
    if let Some(rest) = t.strip_prefix('-').or_else(|| t.strip_prefix('*')) {
        return rest.starts_with(char::is_whitespace) && !rest.trim().is_empty();
    }
    let bytes = t.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i >= bytes.len() {
        return false;
    }
    if bytes[i] != b'.' && bytes[i] != b')' {
        return false;
    }
    let rest = &t[i + 1..];
    rest.starts_with(char::is_whitespace) && !rest.trim().is_empty()
}

/// A program and its arguments. No shell and no `..`.
pub fn check_run(argv: &[String]) -> Result<(), PlanError> {
    if argv.is_empty() || argv.len() > RUN_ARGS {
        return Err(PlanError("run: the program and at most 7 arguments".into()));
    }
    for (i, arg) in argv.iter().enumerate() {
        if arg.is_empty() || arg.len() > ARG_CHARS {
            return Err(PlanError("run: each argument is 1-200 characters".into()));
        }
        if arg.contains("..")
            || arg.chars().any(|c| {
                !c.is_ascii_alphanumeric()
                    && !matches!(c, '_' | '.' | '/' | ':' | '@' | '=' | '+' | '-')
            })
        {
            return Err(PlanError(
                "run: arguments are a program and its arguments, not a shell command".into(),
            ));
        }
        if i == 0 {
            let base = arg.rsplit('/').next().unwrap_or(arg);
            if SHELLS.contains(&base) {
                return Err(PlanError(
                    "run: a shell is not a tool Lucina secrets will start".into(),
                ));
            }
        }
    }
    Ok(())
}

/// An environment variable name. `LUCINA_SECRET` is the usual one.
pub fn check_env(name: &str) -> Result<(), PlanError> {
    let ok = (1..=40).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && name.as_bytes()[0].is_ascii_uppercase()
        && !BLOCKED_ENV.contains(&name);
    if ok {
        Ok(())
    } else {
        Err(PlanError(
            "env: a name like LUCINA_SECRET (not PATH or a loader variable)".into(),
        ))
    }
}

/// The words for whoever runs the tool. `reference` is `secret://…#NAME`.
/// The value is not a parameter, so it cannot appear here.
pub fn brief(reference: &str, plan: &str, env_var: &str, argv: &[String]) -> String {
    let command = if argv.is_empty() {
        "none yet".to_owned()
    } else {
        argv.join(" ")
    };
    format!(
        "Use Lucina secrets. A cloud agent must not see this secret.\n\
         Secret reference: {reference}\n\
         Resolve that reference with Lucina secrets. Do not print it, write it down, or put it in a message.\n\
         Then run this tool, and only this tool. Lucina secrets places the value in the environment variable {env_var} for that process. It is not an argument.\n\
         Tool: {command}\n\
         Plan:\n{plan}\n"
    )
}

/// Start `argv` with the value only in `env_var` (the same placement as
/// `outbound::child_env`). The returned text has the value removed. The
/// process is stopped after 25 seconds. The caller resolves the value from
/// Lucina secrets first; this function does not look anywhere else.
pub fn run_command(
    name: &str,
    value: &SecretValue,
    env_var: &str,
    argv: &[String],
) -> Result<RunOutcome, PlanError> {
    check_env(env_var)?;
    check_run(argv)?;
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .env(env_var, value.expose_secret())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| PlanError(format!("the tool did not start: {e}")))?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > RUN_LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PlanError("the tool ran for more than 25 seconds".into()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(PlanError(format!("the tool did not finish: {e}"))),
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| PlanError(format!("the tool did not finish: {e}")))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(&out.stderr));
    }
    let _ = crate::redactor().try_register(name, value.expose_secret());
    let mut output = crate::redactor().redact(&text).into_owned();
    let raw = value.expose_secret();
    if !raw.is_empty() && output.contains(raw) {
        output = output.replace(raw, &format!("[secret:{name}]"));
    }
    if output.chars().count() > PLAN_CHARS {
        output = output.chars().take(PLAN_CHARS).collect();
        output.push('…');
    }
    Ok(RunOutcome {
        exit: out.status.code().unwrap_or(1),
        output,
    })
}

#[cfg(test)]
mod tests {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;

    use super::*;

    const PLAN: &str =
        "1. Find GBGO_WIFI_PSK in Lucina's secrets.\n2. Run the join tool after it is saved.";

    #[test]
    fn a_two_step_plan_is_kept() {
        let p = check(PLAN).unwrap();
        assert_eq!(p.steps, PLAN);
    }

    #[test]
    fn a_short_plan_or_a_secret_in_it_is_refused() {
        assert!(check("1. Find the secret.").is_err());
        assert!(check("Find it and then run the tool.").is_err());
        let token = "1. Find it.\n2. Run with ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let err = check(token).unwrap_err();
        assert!(!err.0.contains("ghp_"));
    }

    #[test]
    fn the_tool_is_a_program_not_a_shell() {
        check_run(&["lucimail".into(), "list".into(), "givi@au.dk".into()]).unwrap();
        check_run(&["/home/nez/.local/bin/lucimail".into(), "list".into()]).unwrap();
        assert!(check_run(&["bash".into(), "-c".into()]).is_err());
        assert!(check_run(&["sh".into()]).is_err());
        assert!(check_run(&["../../bin/lucimail".into()]).is_err());
        assert!(check_env("LUCIMAIL_PASSWORD").is_ok());
        assert!(check_env("PATH").is_err());
        assert!(check_env("LD_PRELOAD").is_err());
    }

    /// The browser fill (docs/lucina-rust/BROWSER-SECRET-FILL.md) is a program secret_run may
    /// start; the ssh it uses inside stays out of reach of `run`.
    #[test]
    fn the_browser_fill_is_a_tool_and_ssh_is_not() {
        check_run(&[
            "/home/nez/.local/bin/lucinet-fill".into(),
            "--node=00000000000053a0".into(),
            "--host=login.microsoftonline.com".into(),
            "--submit".into(),
        ])
        .unwrap();
        assert!(check_run(&["ssh".into(), "tetris".into()]).is_err());
        assert!(check_run(&["/usr/bin/ssh".into(), "tetris".into()]).is_err());
        assert!(check_run(&["sh".into(), "-c".into()]).is_err());
        assert!(check_run(&[
            "/home/nez/.local/bin/lucinet-fill".into(),
            "--host=a.b; xdotool type x".into()
        ])
        .is_err());
    }

    #[test]
    fn the_mac_signing_unlock_helper_is_accepted_by_secret_run() {
        check_run(&[
            "/home/nez/.local/bin/mac-signing-unlock".into(),
            "--host=MacAarhus".into(),
            "--verify".into(),
        ])
        .unwrap();
        assert!(check_run(&[
            "/home/nez/.local/bin/mac-signing-unlock".into(),
            "--host=MacAarhus; id".into(),
        ])
        .is_err());
    }

    /// Every shape `computer_lucina_secret` builds for `lucinet-fill`
    /// (crates/secretary-mcp/src/computer.rs): both targets, the window title
    /// as URL-safe base64 without padding, an optional click, and the two
    /// optional flags. All of it stays a program and its arguments.
    #[test]
    fn every_browser_fill_argv_shape_passes() {
        const FILL: &str = "/home/nez/.local/bin/lucinet-fill";
        const NET: &str = "--target=lucinanet";
        const WIN: &str = "--target=window";
        const NODE: &str = "--node=00000000000053a0";
        const HOST: &str = "--host=login.microsoftonline.com";
        const TITLE: &str = "--window-b64=U2lnbiBpbiAtIE91dGxvb2s";
        const CLICK: &str = "--click=120:240";
        const NO_CLEAR: &str = "--no-clear";
        const SUBMIT: &str = "--submit";

        let ok = |args: &[&str]| {
            let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            check_run(&argv).unwrap();
        };
        ok(&[FILL, NET, NODE, HOST]);
        ok(&[FILL, NET, NODE, HOST, NO_CLEAR]);
        ok(&[FILL, NET, NODE, HOST, NO_CLEAR, SUBMIT]);
        ok(&[FILL, WIN, TITLE]);
        ok(&[FILL, WIN, TITLE, CLICK, NO_CLEAR, SUBMIT]);
        ok(&[FILL, WIN, TITLE, "--click=0:4096"]);

        let title = URL_SAFE_NO_PAD.decode("U2lnbiBpbiAtIE91dGxvb2s").unwrap();
        assert_eq!(String::from_utf8(title).unwrap(), "Sign in - Outlook");
    }

    /// A window title is base64, so its text is never shell text; a title given
    /// plainly, or a flag with a metacharacter in it, is still refused.
    #[test]
    fn a_title_or_a_flag_carrying_a_shell_is_refused() {
        const FILL: &str = "/home/nez/.local/bin/lucinet-fill";
        let bad = |arg: &str| {
            let argv = vec![FILL.to_owned(), arg.to_owned()];
            assert!(check_run(&argv).is_err(), "{arg} must be refused");
        };
        bad("--window-title=Sign in - Outlook");
        bad("--host=a.b; xdotool type hello");
        bad("--node=$(id)");
        bad("--click=1;2");
        bad("--target=window|xdotool");
        bad("--host=login.microsoftonline.com\n--submit");
        bad("--window-b64=U2lnbi && rm -rf /home/nez");
        bad("--host=a..b");
        assert!(check_run(&["sh".into(), "-c".into()]).is_err());
        assert!(check_run(&["/usr/bin/env".into(), "xdotool".into()]).is_err());
        assert!(check_run(&["sudo".into(), "xdotool".into()]).is_err());
        assert!(check_run(&["ssh".into(), "tetris".into()]).is_err());
    }

    #[test]
    fn the_brief_names_the_reference_and_not_a_value() {
        let job = Job {
            name: "AU_UNI_PASSWORD".into(),
            project: "lucina".into(),
            environment: "prod".into(),
            path: "/".into(),
            env_var: "LUCIMAIL_PASSWORD".into(),
            argv: vec!["lucimail".into(), "list".into()],
        };
        assert_eq!(job.reference(), "secret://lucina/prod#AU_UNI_PASSWORD");
        let text = job.brief(PLAN);
        assert!(text.contains("secret://lucina/prod#AU_UNI_PASSWORD"));
        assert!(text.contains("lucimail list"));
        assert!(text.contains("Lucina secrets"));
        assert!(text.contains("Do not print"));
        assert!(!text.contains("canary-value"));
    }

    #[test]
    fn the_child_gets_the_value_and_the_reply_does_not() {
        let canary = "canary-value-0123456789abcdef";
        let value = SecretValue::new(canary.into());
        let echoed = run_command(
            "AU_UNI_PASSWORD",
            &value,
            "LUCINA_SECRET",
            &["/bin/echo".into(), "ok".into()],
        )
        .unwrap();
        assert_eq!(echoed.exit, 0);
        assert!(echoed.output.contains("ok"));
        assert!(!echoed.output.contains(canary));

        let printenv = if std::path::Path::new("/usr/bin/printenv").exists() {
            "/usr/bin/printenv"
        } else {
            "/bin/printenv"
        };
        let printed = run_command(
            "AU_UNI_PASSWORD",
            &value,
            "LUCINA_SECRET",
            &[printenv.into(), "LUCINA_SECRET".into()],
        )
        .unwrap();
        assert_eq!(printed.exit, 0, "{printed:?}");
        assert!(
            printed.output.contains("[secret:AU_UNI_PASSWORD]"),
            "{printed:?}"
        );
        assert!(!printed.output.contains(canary), "{printed:?}");
    }
}
