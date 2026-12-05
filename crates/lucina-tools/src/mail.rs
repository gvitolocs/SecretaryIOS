//! LucinaMail, the mailbox program. Tools and the HTTP route shell out to it;
//! they never see the OAuth token, which stays in the account file (mode 0600).

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Where the program and the account files live unless the environment says otherwise.
pub const DEFAULT_BIN: &str = "/home/nez/.local/bin/lucinamail";
pub const DEFAULT_DIR: &str = "/home/nez/.config/lucina-rs/mail";

/// One inbox row, as `lucinamail list` prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub uid: u64,
    pub date: String,
    pub from: String,
    pub subject: String,
}

/// One address and the Lucina tools it unlocks, as `lucinamail capabilities` prints them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cap {
    pub address: String,
    pub name: String,
    pub connected: bool,
    pub tools: Vec<String>,
}

impl Cap {
    /// A short line for the capability block: the address, whether it is signed in, and the tools.
    pub fn summary(&self) -> String {
        let state = if self.connected {
            "signed in"
        } else {
            "not signed in"
        };
        format!("{} ({state}): {}", self.address, self.tools.join(" "))
    }

    pub fn allows(&self, tool: &str) -> bool {
        self.tools.iter().any(|name| name == tool)
    }
}

#[derive(Debug, Clone)]
pub struct Mailbox {
    pub bin: PathBuf,
    pub dir: PathBuf,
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
        }
    }

    /// The addresses on this machine and the tools each one allows.
    ///
    /// A current LucinaMail prints `capabilities`. An older one has no such
    /// command; its `status` lists every signed-in mailbox, and each of those
    /// may use every mail tool.
    pub fn capabilities(&self) -> Result<Vec<Cap>, String> {
        match self.run(&["capabilities"]) {
            Ok(out) => parse_capabilities(&out),
            Err(e) if e.contains("unknown command") => self.capabilities_from_status(),
            Err(e) => Err(e),
        }
    }

    fn capabilities_from_status(&self) -> Result<Vec<Cap>, String> {
        let out = self.run(&["status"])?;
        let mut caps = Vec::new();
        for line in out.lines() {
            let mut parts = line.split_whitespace();
            let name = parts.next().unwrap_or("");
            let address = parts.next().unwrap_or("");
            if !address.contains('@') {
                continue;
            }
            caps.push(Cap {
                address: address.to_string(),
                name: name.to_string(),
                connected: true,
                tools: all_tools(),
            });
        }
        Ok(caps)
    }

    /// The account file name to pass to LucinaMail for `tool`.
    ///
    /// `requested` is an address or an account name. With none, the only
    /// signed-in address that has the tool is used. Several means the caller
    /// has to name one. An address that was removed, or whose tool was taken
    /// off, is refused.
    pub fn resolve(&self, requested: Option<&str>, tool: &str) -> Result<String, String> {
        pick(&self.capabilities()?, requested, tool)
    }

    pub fn list(&self, account: &str, count: u32) -> Result<Vec<Listed>, String> {
        let count = count.clamp(1, 50);
        let out = self.run(&["list", account, &count.to_string()])?;
        parse_list(&out)
    }

    pub fn read(&self, account: &str, uid: u64) -> Result<String, String> {
        if uid == 0 {
            return Err("uid must be at least 1".into());
        }
        self.read_id(account, &uid.to_string())
    }

    pub fn read_id(&self, account: &str, id: &str) -> Result<String, String> {
        let id = id.trim();
        if id.is_empty() || id.chars().any(|c| c.is_control()) {
            return Err("the message id is not valid".into());
        }
        self.run(&["read", account, id])
    }

    pub fn folders(&self, account: &str) -> Result<String, String> {
        self.run(&["folders", account])
    }

    pub fn attachments(&self, account: &str, id: &str) -> Result<String, String> {
        self.run(&["attachments", account, id])
    }

    pub fn attachment(&self, account: &str, id: &str, file: &str) -> Result<String, String> {
        if file.trim().is_empty() {
            return Err("attachment needs a file name".into());
        }
        self.run(&["attachment", account, id, file])
    }

    pub fn send(&self, account: &str, to: &str, subject: &str, body: &str) -> Result<(), String> {
        check_email(to)?;
        check_subject(subject)?;
        check_body(body)?;
        let out = self.run(&["send", account, to, subject, body])?;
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

fn all_tools() -> Vec<String> {
    ["mail_list", "mail_read", "mail_attachment", "mail_send", "mail_folders"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

pub fn pick(caps: &[Cap], requested: Option<&str>, tool: &str) -> Result<String, String> {
    let want = requested.map(str::trim).filter(|s| !s.is_empty());
    if let Some(want) = want {
        let hit = caps.iter().find(|cap| {
            cap.address.eq_ignore_ascii_case(want) || cap.name.eq_ignore_ascii_case(want)
        });
        let Some(hit) = hit else {
            return Err("that address is not one of the mailboxes on this machine".into());
        };
        if !hit.connected {
            return Err("that address is not signed in".into());
        }
        if !hit.allows(tool) {
            return Err(format!("that address may not {tool}"));
        }
        return Ok(account_arg(hit));
    }
    let usable: Vec<&Cap> = caps
        .iter()
        .filter(|cap| cap.connected && cap.allows(tool))
        .collect();
    match usable.as_slice() {
        [one] => Ok(account_arg(one)),
        [] => Err(
            "no address can do that. Add one on the LucinaMail desk, or the tool was taken off."
                .into(),
        ),
        many => {
            let names = many
                .iter()
                .map(|cap| cap.address.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!("which address? {names}"))
        }
    }
}

fn account_arg(cap: &Cap) -> String {
    if cap.name.is_empty() {
        cap.address.clone()
    } else {
        cap.name.clone()
    }
}

/// `address \t account name \t connected|missing \t tool tool`.
pub fn parse_capabilities(stdout: &str) -> Result<Vec<Cap>, String> {
    let mut caps = Vec::new();
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(4, '\t');
        let address = parts.next().unwrap_or("").trim();
        let name = parts.next().unwrap_or("").trim();
        let state = parts.next().unwrap_or("").trim();
        let tools = parts.next().unwrap_or("").trim();
        if !address.contains('@') || (state != "connected" && state != "missing") {
            return Err("lucinamail capabilities was not understood".into());
        }
        caps.push(Cap {
            address: address.to_string(),
            name: name.to_string(),
            connected: state == "connected",
            tools: tools.split_whitespace().map(str::to_owned).collect(),
        });
    }
    Ok(caps)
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
        let rows = parse_list("ada@example.com: the inbox is empty\n").unwrap();
        assert!(rows.is_empty());
    }

    #[test]
    fn a_capability_line_names_the_address_and_its_tools() {
        let caps = parse_capabilities(
            "ada@example.com\tada\tconnected\tmail_list mail_read mail_attachment\nbea@example.com\t\tmissing\tmail_send\n",
        )
        .unwrap();
        assert_eq!(caps[0].summary(), "ada@example.com (signed in): mail_list mail_read mail_attachment");
        assert!(caps[0].allows("mail_read"));
        assert!(!caps[0].allows("mail_send"));
        assert!(!caps[1].connected);
        assert_eq!(caps[1].summary(), "bea@example.com (not signed in): mail_send");
        assert!(parse_capabilities("not a line\n").is_err());
    }

    #[test]
    fn the_only_address_that_has_the_tool_is_chosen_and_a_removed_one_is_refused() {
        let caps = [
            Cap {
                address: "ada@example.com".into(),
                name: "ada".into(),
                connected: true,
                tools: vec!["mail_list".into(), "mail_read".into()],
            },
            Cap {
                address: "bea@example.com".into(),
                name: "bea".into(),
                connected: true,
                tools: vec!["mail_send".into()],
            },
        ];
        assert_eq!(pick(&caps, None, "mail_send").unwrap(), "bea");
        assert_eq!(pick(&caps, Some("Ada@Example.com"), "mail_list").unwrap(), "ada");
        assert!(pick(&caps, Some("ada@example.com"), "mail_send")
            .unwrap_err()
            .contains("may not"));
        assert!(pick(&caps, Some("gone@example.com"), "mail_list").is_err());
        assert!(pick(&caps, None, "mail_list").is_ok());
        let both = [
            caps[0].clone(),
            Cap {
                address: "cy@example.com".into(),
                name: "cy".into(),
                connected: true,
                tools: vec!["mail_list".into()],
            },
        ];
        assert!(pick(&both, None, "mail_list").unwrap_err().contains("which address"));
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
        };
        box_.send("ada", "a@b.co", "Hi", "Hello.").unwrap();
        let args = std::fs::read_to_string(dir.join("seen-args")).unwrap();
        assert_eq!(args, "send\nada\na@b.co\n");
        assert_eq!(
            std::fs::read_to_string(dir.join("seen-dir"))
                .unwrap()
                .trim(),
            dir.to_str().unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
