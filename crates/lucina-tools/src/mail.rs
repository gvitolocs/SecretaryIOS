//! LucinaMail, the mailbox program. Tools and the HTTP route shell out to it;
//! they never see the OAuth token, which stays in the account file (mode 0600).

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Where the program and the account files live unless the environment says otherwise.
pub const DEFAULT_BIN: &str = "/home/nez/.local/bin/lucinamail";
pub const DEFAULT_DIR: &str = "/home/nez/.config/lucina-rs/mail";
pub const DEFAULT_ACCOUNT: &str = "mylucina20";

/// One inbox row, as `lucinamail list` prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub uid: u64,
    pub date: String,
    pub from: String,
    pub subject: String,
}

#[derive(Debug, Clone)]
pub struct Mailbox {
    pub bin: PathBuf,
    pub dir: PathBuf,
    pub account: String,
}

impl Mailbox {
    pub fn from_env() -> Self {
        Self {
            bin: std::env::var_os("LUCINAMAIL_BIN")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(DEFAULT_BIN)),
            dir: std::env::var_os("LUCINAMAIL_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(DEFAULT_DIR)),
            account: DEFAULT_ACCOUNT.into(),
        }
    }

    pub fn list(&self, count: u32) -> Result<Vec<Listed>, String> {
        let count = count.clamp(1, 50);
        let out = self.run(&["list", &self.account, &count.to_string()])?;
        parse_list(&out)
    }

    pub fn read(&self, uid: u64) -> Result<String, String> {
        if uid == 0 {
            return Err("uid must be at least 1".into());
        }
        self.run(&["read", &self.account, &uid.to_string()])
    }

    pub fn send(&self, to: &str, subject: &str, body: &str) -> Result<(), String> {
        check_email(to)?;
        check_subject(subject)?;
        check_body(body)?;
        let out = self.run(&["send", &self.account, to, subject, body])?;
        if !out.contains("sent to ") {
            return Err("lucinamail did not confirm the send".into());
        }
        Ok(())
    }

    fn run(&self, args: &[&str]) -> Result<String, String> {
        let mut cmd = Command::new(&self.bin);
        cmd.args(args)
            .env("LUCINAMAIL_DIR", &self.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("lucinamail is not available ({e})"))?;
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let (tx_out, rx_out) = std::sync::mpsc::channel();
        let (tx_err, rx_err) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            if let Some(mut pipe) = stdout_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            let _ = tx_out.send(buf);
        });
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            if let Some(mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            let _ = tx_err.send(buf);
        });
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() > RUN_LIMIT => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("lucinamail took too long".into());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(format!("lucinamail is not available ({e})")),
            }
        };
        let stdout = rx_out.recv().unwrap_or_default();
        let stderr = rx_err.recv().unwrap_or_default();
        if status.success() {
            return Ok(String::from_utf8_lossy(&stdout).into_owned());
        }
        Err(public_failure(&stderr, &stdout))
    }
}

/// The program's own error line, never a token that might have leaked into it.
pub fn public_failure(stderr: &[u8], stdout: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let stdout = String::from_utf8_lossy(stdout);
    let line = stderr
        .lines()
        .chain(stdout.lines())
        .find(|l| l.starts_with("lucinamail:"))
        .unwrap_or("lucinamail failed");
    let line: String = line.chars().take(300).collect();
    let lower = line.to_ascii_lowercase();
    if lower.contains("bearer")
        || lower.contains("refresh_token")
        || lower.contains("client_secret")
        || line.contains("ya29.")
    {
        return "lucinamail failed".into();
    }
    line
}

pub fn parse_list(stdout: &str) -> Result<Vec<Listed>, String> {
    let mut rows = Vec::new();
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if line.contains("the inbox is empty") {
            return Ok(Vec::new());
        }
        rows.push(
            parse_list_line(line)
                .ok_or_else(|| "lucinamail list was not understood".to_string())?,
        );
    }
    Ok(rows)
}

pub fn parse_list_line(line: &str) -> Option<Listed> {
    let mut parts = line.splitn(4, '\t');
    let uid = parts.next()?.parse().ok()?;
    Some(Listed {
        uid,
        date: parts.next()?.to_owned(),
        from: parts.next()?.to_owned(),
        subject: parts.next()?.to_owned(),
    })
}

pub fn check_email(to: &str) -> Result<(), String> {
    let ok = to.len() <= 200
        && to.is_ascii()
        && !to
            .chars()
            .any(|c| c.is_whitespace() || c == '<' || c == '>' || c == '"' || c == ',')
        && to.split_once('@').is_some_and(|(local, host)| {
            !local.is_empty()
                && host.contains('.')
                && !host.starts_with('.')
                && !host.ends_with('.')
        });
    if ok {
        Ok(())
    } else {
        Err("that is not an email address".into())
    }
}

pub fn check_subject(subject: &str) -> Result<(), String> {
    let n = subject.chars().count();
    if n == 0
        || n > 200
        || subject
            .chars()
            .any(|c| c == '\n' || c == '\r' || c.is_control())
    {
        return Err("the subject must be one line, at most 200 characters".into());
    }
    Ok(())
}

pub fn check_body(body: &str) -> Result<(), String> {
    if body.chars().count() > 20_000 || body.contains('\0') {
        return Err("the message is too long".into());
    }
    if body.trim().is_empty() {
        return Err("the message is empty".into());
    }
    Ok(())
}

/// How long one LucinaMail run may take before the caller gives up.
pub const RUN_LIMIT: Duration = Duration::from_secs(25);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_line_is_uid_date_from_subject() {
        let row = parse_list_line("34\tWed, 02 Dec 2026 14:01:20 +0000\tTradera\tNæsten færdig!")
            .unwrap();
        assert_eq!(row.uid, 34);
        assert_eq!(row.from, "Tradera");
        assert_eq!(row.subject, "Næsten færdig!");
    }

    #[test]
    fn an_empty_inbox_is_an_empty_list() {
        let rows = parse_list("mylucina20@gmail.com: the inbox is empty\n").unwrap();
        assert!(rows.is_empty());
    }

    #[test]
    fn addresses_and_subjects_are_one_line() {
        assert!(check_email("vitologiuseppe17@gmail.com").is_ok());
        assert!(check_email("not an email").is_err());
        assert!(check_email("a@b").is_err());
        assert!(check_subject("Hello from Lucina").is_ok());
        assert!(check_subject("two\nlines").is_err());
        assert!(check_body("This is Lucina.").is_ok());
        assert!(check_body("  ").is_err());
    }

    #[test]
    fn a_leaked_token_is_not_the_error() {
        let msg = public_failure(b"lucinamail: bearer ya29.SECRET\n", b"");
        assert_eq!(msg, "lucinamail failed");
        let msg = public_failure(b"lucinamail: Google did not return an access token\n", b"");
        assert!(msg.contains("access token"));
    }

    #[test]
    fn the_program_is_given_arguments_not_a_shell() {
        let dir = std::env::temp_dir().join(format!("lucinamail-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-lucinamail");
        std::fs::write(
            &bin,
            "#!/bin/sh\nprintf '%s\\n' \"$LUCINAMAIL_DIR\" > \"$LUCINAMAIL_DIR/seen-dir\"\nprintf '%s\\n' \"$1\" \"$2\" \"$3\" > \"$LUCINAMAIL_DIR/seen-args\"\necho sent to \"$3\"\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&bin).unwrap().permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(&bin, p).unwrap();
        }
        let box_ = Mailbox {
            bin,
            dir: dir.clone(),
            account: "mylucina20".into(),
        };
        box_.send("a@b.co", "Hi", "Hello.").unwrap();
        let args = std::fs::read_to_string(dir.join("seen-args")).unwrap();
        assert_eq!(args, "send\nmylucina20\na@b.co\n");
        assert_eq!(
            std::fs::read_to_string(dir.join("seen-dir"))
                .unwrap()
                .trim(),
            dir.to_str().unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
