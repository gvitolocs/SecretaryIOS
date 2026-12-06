//! LuciMail, the mailbox program. Tools and the HTTP route shell out to it;
//! they never see the OAuth token, which stays in the account file (mode 0600).

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Where the program and the account files live unless the environment says otherwise.
pub const DEFAULT_BIN: &str = "/home/nez/.local/bin/lucimail";
pub const DEFAULT_DIR: &str = "/home/nez/.config/lucina-rs/mail";

/// One inbox row, as `lucimail list` prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub uid: u64,
    pub date: String,
    pub from: String,
    pub subject: String,
}

/// One address and the Lucina tools it unlocks, as `lucimail capabilities` prints them.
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
    /// `LUCIMAIL_SSH`: run `bin` on this host (Juno) instead of on this machine.
    pub ssh_host: Option<String>,
}

fn env_os(name: &str, old: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os(old).filter(|v| !v.is_empty()))
}

impl Mailbox {
    pub fn from_env() -> Self {
        let ssh_host = std::env::var("LUCIMAIL_SSH")
            .ok()
            .map(|host| host.trim().to_string())
            .filter(|host| !host.is_empty())
            .or_else(|| {
                std::env::var("LUCINAMAIL_SSH")
                    .ok()
                    .map(|host| host.trim().to_string())
                    .filter(|host| !host.is_empty())
            });
        Self {
            bin: env_os("LUCIMAIL_BIN", "LUCINAMAIL_BIN")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(DEFAULT_BIN)),
            dir: env_os("LUCIMAIL_DIR", "LUCINAMAIL_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(DEFAULT_DIR)),
            ssh_host,
        }
    }

    /// The addresses LuciMail knows, and the tools each one allows.
    ///
    /// A current LuciMail prints `capabilities`. The program on Juno has no
    /// such command: the account list is the signed-in mailboxes, and
    /// `entity` is the desk. An older one again has `status`, and each
    /// signed-in mailbox may use every mail tool.
    pub fn capabilities(&self) -> Result<Vec<Cap>, String> {
        match self.run(&["capabilities"]) {
            Ok(out) => parse_capabilities(&out),
            Err(e) if unknown_command(&e) => self.capabilities_without_that_command(),
            Err(e) => Err(e),
        }
    }

    fn capabilities_without_that_command(&self) -> Result<Vec<Cap>, String> {
        match self.capabilities_from_juno() {
            Ok(caps) => Ok(caps),
            Err(e) if unknown_command(&e) || e.contains("not understood") => {
                match self.capabilities_from_status() {
                    Ok(caps) => Ok(caps),
                    Err(status)
                        if unknown_command(&status) || status.contains("not understood") =>
                    {
                        Err(e)
                    }
                    Err(status) => Err(status),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Juno's LuciMail: no `capabilities`. Signed-in accounts come from the
    /// bare command. Desk grants come from each entity. A grant with no
    /// account file is not signed in. A signed-in account that no entity
    /// names stays usable, because a run with no `--entity` may use every account.
    fn capabilities_from_juno(&self) -> Result<Vec<Cap>, String> {
        let accounts = parse_account_list(&self.run(&[])?)?;
        let names = match self.run(&["entities"]) {
            Ok(out) => parse_entity_names(&out),
            Err(e) if unknown_command(&e) => return Ok(accounts_as_caps(&accounts)),
            Err(e) => return Err(e),
        };
        let mut grants = Vec::new();
        for name in &names {
            grants.extend(parse_grants(&self.run(&["entity", name])?)?);
        }
        Ok(merge_accounts_and_grants(&accounts, &grants))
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

    /// The account file name to pass to LuciMail for `tool`.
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
            return Err("lucimail did not confirm the send".into());
        }
        Ok(())
    }

    fn run(&self, args: &[&str]) -> Result<String, String> {
        let mut cmd = match &self.ssh_host {
            Some(host) => {
                let host = ssh_host(host)?;
                let remote = remote_command(&self.dir, &self.bin, args);
                let ssh_bin = env_os("LUCIMAIL_SSH_BIN", "LUCINAMAIL_SSH_BIN")
                    .unwrap_or_else(|| "ssh".into());
                let mut cmd = Command::new(ssh_bin);
                cmd.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8"])
                    .arg(host)
                    .arg(remote);
                cmd
            }
            None => {
                let mut cmd = Command::new(&self.bin);
                cmd.args(args).env("LUCIMAIL_DIR", &self.dir);
                cmd
            }
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("lucimail is not available ({e})"))?;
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
                    return Err("lucimail took too long".into());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(format!("lucimail is not available ({e})")),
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

fn unknown_command(err: &str) -> bool {
    err.to_ascii_lowercase().contains("unknown command")
}

/// A hostname or an ssh config alias. Nothing that the remote shell could read as code.
pub fn ssh_host(host: &str) -> Result<String, String> {
    let ok = !host.is_empty()
        && host.len() <= 80
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_');
    if ok {
        Ok(host.to_string())
    } else {
        Err("lucimail ssh host is not a hostname".into())
    }
}

/// One remote command. Each argument is single-quoted, so a subject or a body
/// cannot become a second command on Juno.
pub fn remote_command(dir: &std::path::Path, bin: &std::path::Path, args: &[&str]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 2);
    let quoted = sh_quote(&dir.to_string_lossy());
    parts.push(format!("LUCIMAIL_DIR={quoted}"));
    // The binary on Juno still reads the previous name until it is rebuilt.
    parts.push(format!("LUCINAMAIL_DIR={quoted}"));
    parts.push(sh_quote(&bin.to_string_lossy()));
    for arg in args {
        parts.push(sh_quote(arg));
    }
    parts.join(" ")
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// `LuciMail 0.1.0` then `name  address` for each signed-in account.
pub fn parse_account_list(stdout: &str) -> Result<Vec<(String, String)>, String> {
    let mut rows = Vec::new();
    let mut banner = false;
    let mut none = false;
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with("LuciMail") || line.starts_with("LucinaMail") {
            banner = true;
            continue;
        }
        if line.starts_with("No account") {
            none = true;
            continue;
        }
        let mut parts = line.split_whitespace();
        let name = parts.next().unwrap_or("");
        let address = parts.next().unwrap_or("");
        if address.contains('@') && parts.next().is_none() && !name.is_empty() {
            rows.push((name.to_string(), address.to_string()));
            continue;
        }
        return Err("lucimail accounts were not understood".into());
    }
    if rows.is_empty() && !banner && !none {
        return Err("lucimail accounts were not understood".into());
    }
    Ok(rows)
}

/// `Personal  5` — the entity name is the first word.
pub fn parse_entity_names(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| {
            let name = line.split_whitespace().next().unwrap_or("");
            if name.is_empty()
                || name.starts_with('#')
                || name.starts_with("LuciMail")
                || name.starts_with("LucinaMail")
            {
                None
            } else {
                Some(name.to_string())
            }
        })
        .collect()
}

/// `address \t list read send folders`, the desk's own action names.
pub fn parse_grants(stdout: &str) -> Result<Vec<(String, Vec<String>)>, String> {
    let mut grants = Vec::new();
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, '\t');
        let address = parts.next().unwrap_or("").trim();
        let actions = parts.next().unwrap_or("").trim();
        if !address.contains('@') {
            return Err("lucimail entity was not understood".into());
        }
        grants.push((address.to_string(), mail_tools(actions)));
    }
    Ok(grants)
}

fn mail_tools(actions: &str) -> Vec<String> {
    let mut tools = Vec::new();
    for action in actions.split_whitespace() {
        match action {
            "list" => tools.push("mail_list".into()),
            "read" => {
                tools.push("mail_read".into());
                tools.push("mail_attachment".into());
            }
            "send" => tools.push("mail_send".into()),
            "folders" => tools.push("mail_folders".into()),
            "mail_list" | "mail_read" | "mail_attachment" | "mail_send" | "mail_folders" => {
                tools.push(action.to_string());
            }
            _ => {}
        }
    }
    tools
}

fn accounts_as_caps(accounts: &[(String, String)]) -> Vec<Cap> {
    accounts
        .iter()
        .map(|(name, address)| Cap {
            address: address.clone(),
            name: name.clone(),
            connected: true,
            tools: all_tools(),
        })
        .collect()
}

/// Grants first. A signed-in account fills in the grant with the same address,
/// or is added on its own when no entity names it.
pub fn merge_accounts_and_grants(
    accounts: &[(String, String)],
    grants: &[(String, Vec<String>)],
) -> Vec<Cap> {
    let mut caps: Vec<Cap> = grants
        .iter()
        .map(|(address, tools)| Cap {
            address: address.clone(),
            name: String::new(),
            connected: false,
            tools: tools.clone(),
        })
        .collect();
    for (name, address) in accounts {
        if let Some(cap) = caps
            .iter_mut()
            .find(|cap| cap.address.eq_ignore_ascii_case(address))
        {
            cap.connected = true;
            cap.name = name.clone();
        } else {
            caps.push(Cap {
                address: address.clone(),
                name: name.clone(),
                connected: true,
                tools: all_tools(),
            });
        }
    }
    caps
}

fn all_tools() -> Vec<String> {
    [
        "mail_list",
        "mail_read",
        "mail_attachment",
        "mail_send",
        "mail_folders",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

pub fn pick(caps: &[Cap], requested: Option<&str>, tool: &str) -> Result<String, String> {
    let want = requested.map(str::trim).filter(|s| !s.is_empty());
    if let Some(want) = want {
        let hits: Vec<_> = caps
            .iter()
            .filter(|cap| {
                cap.address.eq_ignore_ascii_case(want) || cap.name.eq_ignore_ascii_case(want)
            })
            .collect();
        let hit = hits
            .iter()
            .copied()
            .find(|cap| cap.connected)
            .or_else(|| hits.first().copied());
        let Some(hit) = hit else {
            return Err("that address is not one of the LuciMail addresses".into());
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
            "no address can do that. Add one on the LuciMail desk, or the tool was taken off."
                .into(),
        ),
        many => {
            let names = many
                .iter()
                .map(|cap| cap.address.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "which address? Set account to the From address. These can send: {names}"
            ))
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
            return Err("lucimail capabilities was not understood".into());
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
        .find(|l| l.starts_with("lucimail:") || l.starts_with("lucinamail:"))
        .unwrap_or("lucimail failed");
    let line: String = line.chars().take(300).collect();
    let lower = line.to_ascii_lowercase();
    if lower.contains("bearer")
        || lower.contains("refresh_token")
        || lower.contains("client_secret")
        || line.contains("ya29.")
    {
        return "lucimail failed".into();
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
            parse_list_line(line).ok_or_else(|| "lucimail list was not understood".to_string())?,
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

/// How long one LuciMail run may take before the caller gives up.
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
        assert_eq!(
            caps[0].summary(),
            "ada@example.com (signed in): mail_list mail_read mail_attachment"
        );
        assert!(caps[0].allows("mail_read"));
        assert!(!caps[0].allows("mail_send"));
        assert!(!caps[1].connected);
        assert_eq!(
            caps[1].summary(),
            "bea@example.com (not signed in): mail_send"
        );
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
        assert_eq!(
            pick(&caps, Some("Ada@Example.com"), "mail_list").unwrap(),
            "ada"
        );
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
        assert!(pick(&both, None, "mail_list")
            .unwrap_err()
            .contains("which address"));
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
        let msg = public_failure(b"lucimail: bearer ya29.SECRET\n", b"");
        assert_eq!(msg, "lucimail failed");
        let msg = public_failure(b"lucimail: Google did not return an access token\n", b"");
        assert!(msg.contains("access token"));
    }

    #[test]
    fn the_program_is_given_arguments_not_a_shell() {
        let dir = std::env::temp_dir().join(format!("lucimail-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-lucimail");
        std::fs::write(
            &bin,
            "#!/bin/sh\nprintf '%s\\n' \"$LUCIMAIL_DIR\" > \"$LUCIMAIL_DIR/seen-dir\"\nprintf '%s\\n' \"$1\" \"$2\" \"$3\" > \"$LUCIMAIL_DIR/seen-args\"\necho sent to \"$3\"\n",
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
            ssh_host: None,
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

    #[test]
    fn juno_accounts_and_desk_grants_become_one_list() {
        let accounts = parse_account_list(
            "LuciMail 0.1.0\nau810677  au810677@uni.au.dk\nmylucina20  mylucina20@gmail.com\n",
        )
        .unwrap();
        assert_eq!(accounts[0].0, "au810677");
        let grants = parse_grants("gvitolocs@gmail.com\tlist read send folders\n").unwrap();
        assert_eq!(
            grants[0].1,
            vec![
                "mail_list",
                "mail_read",
                "mail_attachment",
                "mail_send",
                "mail_folders"
            ]
        );
        let caps = merge_accounts_and_grants(&accounts, &grants);
        assert!(!caps[0].connected);
        assert_eq!(caps[0].address, "gvitolocs@gmail.com");
        assert!(caps[1].connected && caps[1].name == "au810677");
        assert!(caps[2].allows("mail_send"));
        assert!(parse_account_list("No account in /data/lucina/mail.\n")
            .unwrap()
            .is_empty());
        let previous =
            parse_account_list("LucinaMail 0.1.0\ngvitolocs  gvitolocs@gmail.com\n").unwrap();
        assert_eq!(previous[0].1, "gvitolocs@gmail.com");
        assert!(parse_account_list("usage: lucimail\n").is_err());
        assert_eq!(
            parse_entity_names("Personal  5\n"),
            vec!["Personal".to_string()]
        );
    }

    #[test]
    fn the_remote_command_quotes_the_body() {
        let cmd = remote_command(
            std::path::Path::new("/data/lucina/mail"),
            std::path::Path::new("/data/lucina/apps/lucimail"),
            &["send", "ada", "a@b.co", "Hi", "it's a line\n"],
        );
        assert_eq!(
            cmd,
            "LUCIMAIL_DIR='/data/lucina/mail' LUCINAMAIL_DIR='/data/lucina/mail' '/data/lucina/apps/lucimail' 'send' 'ada' 'a@b.co' 'Hi' 'it'\\''s a line\n'"
        );
        assert!(ssh_host("juno").is_ok());
        assert!(ssh_host("juno 001").is_err());
        assert!(ssh_host("juno;reboot").is_err());
    }

    #[test]
    fn an_ssh_host_runs_lucimail_on_that_machine() {
        let dir = std::env::temp_dir().join(format!("lucimail-ssh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ssh = dir.join("ssh");
        std::fs::write(
            &ssh,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$LUCIMAIL_SSH_LOG\"\necho sent to quoted\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&ssh).unwrap().permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(&ssh, p).unwrap();
        }
        std::env::set_var("LUCIMAIL_SSH_BIN", &ssh);
        std::env::set_var("LUCIMAIL_SSH_LOG", dir.join("ssh-args"));
        let box_ = Mailbox {
            bin: std::path::PathBuf::from("/data/lucina/apps/lucimail"),
            dir: std::path::PathBuf::from("/data/lucina/mail"),
            ssh_host: Some("juno".into()),
        };
        let sent = box_.send("ada", "a@b.co", "Hi", "Hello.");
        std::env::remove_var("LUCIMAIL_SSH_BIN");
        std::env::remove_var("LUCIMAIL_SSH_LOG");
        sent.unwrap();
        let seen = std::fs::read_to_string(dir.join("ssh-args")).unwrap();
        assert!(seen.contains("BatchMode=yes"), "{seen}");
        assert!(seen.contains("juno"), "{seen}");
        assert!(seen.contains("/data/lucina/apps/lucimail"), "{seen}");
        assert!(seen.contains("LUCIMAIL_DIR='/data/lucina/mail'"), "{seen}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_program_without_capabilities_uses_the_account_list_and_the_desk() {
        let dir = std::env::temp_dir().join(format!("lucimail-juno-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-lucimail");
        std::fs::write(
            &bin,
            r#"#!/bin/sh
if [ "$1" = capabilities ]; then
  echo "lucimail: unknown command capabilities" >&2
  exit 1
fi
if [ "$1" = entities ]; then
  echo "Personal  1"
  exit 0
fi
if [ "$1" = entity ]; then
  printf '%s\n' "gvitolocs@gmail.com	list read send"
  exit 0
fi
printf '%s\n' "LuciMail 0.1.0" "mylucina20  mylucina20@gmail.com"
"#,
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
            ssh_host: None,
        };
        let caps = box_.capabilities().unwrap();
        assert_eq!(caps[0].address, "gvitolocs@gmail.com");
        assert!(!caps[0].connected);
        assert!(caps[0].allows("mail_send"));
        assert!(!caps[0].allows("mail_folders"));
        assert_eq!(caps[1].name, "mylucina20");
        assert!(caps[1].connected);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
