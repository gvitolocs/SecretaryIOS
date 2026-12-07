//! LuciMail, the mailbox program. Tools and the HTTP route shell out to it;
//! they never see the OAuth token, which stays in the account file (mode 0600).

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Where the program and the account files live unless the environment says otherwise.
pub const DEFAULT_BIN: &str = "/home/nez/.local/bin/lucimail";
pub const DEFAULT_DIR: &str = "/home/nez/.config/lucina-rs/mail";

/// One inbox row, as `lucimail list` prints it.
///
/// `id` is what the program printed and what `read` is given back: an IMAP uid
/// for a Gmail mailbox, an opaque Microsoft Graph id (`AAMkADJk…`) for an
/// Outlook or university one. `uid` is the same value when it is a number, so
/// a caller that only knows uids still sees 0 for a letter it cannot order by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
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
        let grants: Vec<(String, Vec<String>)> = self
            .entities()?
            .iter()
            .flat_map(|entity| entity.grants.iter())
            .map(|grant| (grant.address.clone(), mail_tools_for(&grant.actions)))
            .collect();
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
        self.list_in(account, count, DEFAULT_FOLDER)
    }

    /// The newest messages of one folder. The inbox is what the program lists
    /// with no third argument, so it is never named to it.
    pub fn list_in(&self, account: &str, count: u32, folder: &str) -> Result<Vec<Listed>, String> {
        let count = count.clamp(1, 50);
        let count = count.to_string();
        let folder_arg = if is_default_folder(folder) {
            None
        } else {
            Some(safe_folder(folder).ok_or("that is not a folder name")?)
        };
        let mut args = vec!["list", account, count.as_str()];
        if let Some(folder) = folder_arg.as_deref() {
            args.push(folder);
        }
        let out = self.run(&args)?;
        parse_list(&out)
    }

    pub fn read(&self, account: &str, uid: u64) -> Result<String, String> {
        if uid == 0 {
            return Err("uid must be at least 1".into());
        }
        self.read_id(account, &uid.to_string())
    }

    pub fn read_id(&self, account: &str, id: &str) -> Result<String, String> {
        let id = self.message_id(id)?;
        self.run(&["read", account, &id])
    }

    /// One message with its HTML and its files. `read-json` is the current
    /// program; an older one has no such command, or answers in some other
    /// shape, and the plain `read` of the same message is returned instead.
    pub fn read_body(&self, account: &str, id: &str, folder: &str) -> Result<Body, String> {
        let id = self.message_id(id)?;
        let mut args = vec!["read-json", account, id.as_str()];
        let folder = if is_default_folder(folder) {
            String::new()
        } else {
            safe_folder(folder).ok_or("that is not a folder name")?
        };
        if !folder.is_empty() {
            args.push(folder.as_str());
        }
        match self.run(&args) {
            Ok(out) => match parse_read_json(&out) {
                Some(body) => Ok(body),
                None => plain_read(self, account, &id),
            },
            Err(e) if missing_command(&e) => plain_read(self, account, &id),
            Err(e) => Err(e),
        }
    }

    /// A message id the program may be handed: an IMAP uid or a Graph id, one
    /// word and nothing the remote shell could read as more than an argument.
    fn message_id(&self, id: &str) -> Result<String, String> {
        let id = id.trim();
        if id.is_empty() || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("the message id is not valid".into());
        }
        Ok(id.to_string())
    }

    pub fn folders(&self, account: &str) -> Result<String, String> {
        self.run(&["folders", account])
    }

    /// The folders as rows. A program without the command, or an answer that
    /// is not a list, gets the six every mailbox has.
    pub fn folder_list(&self, account: &str) -> Vec<Folder> {
        match self.run(&["folders", account]) {
            Ok(out) => {
                let folders = parse_folders(&out);
                if folders.is_empty() {
                    standard_folders()
                } else {
                    folders
                }
            }
            Err(_) => standard_folders(),
        }
    }

    /// The desk: every entity and what it grants. A program without the
    /// command has no entities.
    pub fn entities(&self) -> Result<Vec<Entity>, String> {
        let names = match self.run(&["entities"]) {
            Ok(out) => parse_entity_names(&out),
            Err(e) if missing_command(&e) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut entities = Vec::new();
        for name in names {
            let out = match self.run(&["entity", &name]) {
                Ok(out) => out,
                Err(e) if missing_command(&e) => return Ok(Vec::new()),
                Err(e) => return Err(e),
            };
            entities.push(Entity {
                grants: parse_actions(&out)?,
                name,
            });
        }
        Ok(entities)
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

/// The text of a message, from a program that has no `read-json`. The folder
/// is not passed: the old command only reads the inbox.
fn plain_read(box_: &Mailbox, account: &str, id: &str) -> Result<Body, String> {
    Ok(Body {
        text: box_.run(&["read", account, id])?,
        html: None,
        attachments: Vec::new(),
    })
}

fn unknown_command(err: &str) -> bool {
    err.to_ascii_lowercase().contains("unknown command")
}

/// The program does not have this command, rather than it failing.
fn missing_command(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    unknown_command(err)
        || lower.contains("unknown subcommand")
        || lower.contains("unrecognized")
        || lower.contains("invalid command")
        || lower.contains("no such command")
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

/// One folder, as the mail screens list it. `id` is what `list` is given back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub id: String,
    pub name: String,
    /// What the folder holds: `inbox`, `sent`, `drafts`, `junk`, `promotions`,
    /// `trash`, `archive` or `other`.
    pub kind: String,
}

/// One file on a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    pub size: Option<u64>,
    pub mime: Option<String>,
}

/// A message opened: the text, the HTML when the letter has any, and its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Body {
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
}

/// One address an entity may write to, and what the desk ticked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub address: String,
    pub actions: Vec<String>,
}

/// One entity on the LuciMail desk, and the addresses it grants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entity {
    pub name: String,
    pub grants: Vec<Grant>,
}

/// The folder every mail route uses when the caller does not name one.
pub const DEFAULT_FOLDER: &str = "inbox";

/// What a mailbox holds when the program will not say.
pub fn standard_folders() -> Vec<Folder> {
    [
        ("inbox", "Inbox"),
        ("sent", "Sent"),
        ("drafts", "Drafts"),
        ("junk", "Junk"),
        ("promotions", "Promotions"),
        ("trash", "Trash"),
    ]
    .into_iter()
    .map(|(id, name)| Folder {
        id: id.to_string(),
        name: name.to_string(),
        kind: folder_kind(name).to_string(),
    })
    .collect()
}

/// The kind of folder a name says.
pub fn folder_kind(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if has(&["inbox"]) {
        "inbox"
    } else if has(&["sent", "postsendt", "gesendet"]) {
        "sent"
    } else if has(&["draft", "kladde", "utkast"]) {
        "drafts"
    } else if has(&["junk", "spam", "uønsket", "blasted"]) {
        "junk"
    } else if has(&[
        "promo",
        "commercial",
        "newsletter",
        "market",
        "tilbud",
        "social",
        "updates",
        "forums",
    ]) {
        "promotions"
    } else if has(&["archive", "arkiv"]) {
        // An archive is its own kind: it is not a place letters are waited for.
        "archive"
    } else if has(&["trash", "deleted", "slettet", "papirkurv"])
        || lower
            .split(['/', ' '])
            .any(|word| word == "bin" || word == "trash")
    {
        "trash"
    } else {
        "other"
    }
}

/// A folder name LuciMail may be handed: the mailbox words, nothing the shell
/// or an IMAP command could read as more than a name.
pub fn safe_folder(raw: &str) -> Option<String> {
    let name = raw.trim();
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with(['-', '.'])
        && !name.ends_with('/')
        && !name.contains("..")
        && name.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ' ' | '[' | ']' | '&')
        });
    if ok {
        Some(name.to_string())
    } else {
        None
    }
}

/// The inbox, however it is written. It is the folder LuciMail lists with no
/// third argument, so it is never passed as one.
pub fn is_default_folder(folder: &str) -> bool {
    folder.trim().eq_ignore_ascii_case(DEFAULT_FOLDER)
}

/// The rows newer than `since_uid`. `None` keeps them all.
///
/// A Graph row has no uid, so no cursor can say it is old: it is always kept.
pub fn since_filter(rows: Vec<Listed>, since_uid: Option<u64>) -> Vec<Listed> {
    match since_uid {
        Some(uid) => rows
            .into_iter()
            .filter(|row| row.uid == 0 || row.uid > uid)
            .collect(),
        None => rows,
    }
}

/// One mailbox's folders. A name per line, or `id \t name \t flags`; the IMAP
/// `\` flags are read, and a `\Noselect` folder is left out. Junk of one
/// provider and spam of another come out as the same kind.
pub fn parse_folders(stdout: &str) -> Vec<Folder> {
    let text = stdout.trim();
    if text.starts_with('{') || text.starts_with('[') {
        if let Some(folders) = folders_from_json(text) {
            return folders;
        }
    }
    let mut folders = Vec::new();
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r').trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with("LuciMail")
            || line.starts_with("LucinaMail")
            || line.starts_with("usage:")
            || line.contains('@')
            || line.to_ascii_lowercase().contains("no folder")
        {
            continue;
        }
        let line = line.trim_start_matches(['-', '*', '•', ':', ' ']).trim();
        let mut parts = line
            .split('\t')
            .map(str::trim)
            .filter(|part| !part.is_empty());
        let Some(first) = parts.next() else { continue };
        let first = first.trim_matches(|c| c == '"' || c == '\'' || c == '<' || c == '>');
        let Some(id) = safe_folder(first) else {
            continue;
        };
        let mut name = String::new();
        let mut kind = String::new();
        let mut selectable = true;
        for part in parts {
            if let Some(flag) = part.strip_prefix('\\') {
                if flag.eq_ignore_ascii_case("noselect") {
                    selectable = false;
                } else if folder_kind(flag) != "other" {
                    kind = folder_kind(flag).to_string();
                }
                continue;
            }
            if part.chars().all(|c| c.is_ascii_digit()) {
                continue; // a count, not a name
            }
            if name.is_empty() {
                name = part.to_string();
            }
        }
        if !selectable || folders.iter().any(|folder: &Folder| folder.id == id) {
            continue;
        }
        if name.is_empty() {
            name = id.clone();
        }
        if kind == "other" || kind.is_empty() {
            kind = folder_kind(&id).to_string();
        }
        if kind == "other" {
            kind = folder_kind(&name).to_string();
        }
        folders.push(Folder { id, name, kind });
    }
    folders
}

/// The same list when the program answers in JSON.
fn folders_from_json(text: &str) -> Option<Vec<Folder>> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let items = match value {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Object(map) => map
            .get("folders")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default(),
        _ => return None,
    };
    let mut folders = Vec::new();
    for item in items {
        let get = |keys: &[&str]| -> Option<String> {
            keys.iter().find_map(|key| {
                item.get(*key)
                    .and_then(serde_json::Value::as_str)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
            })
        };
        let flags: Vec<String> = item
            .get("flags")
            .and_then(serde_json::Value::as_array)
            .map(|flags| {
                flags
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if flags.iter().any(|flag| {
            flag.trim_start_matches('\\')
                .eq_ignore_ascii_case("noselect")
        }) {
            continue;
        }
        let id = match &item {
            serde_json::Value::String(id) => id.clone(),
            _ => get(&["id", "name", "folder", "path"]).unwrap_or_default(),
        };
        let Some(id) = safe_folder(&id) else { continue };
        let name = get(&["name", "displayName", "display_name"]).unwrap_or_else(|| id.clone());
        let kind = get(&["kind", "specialUse", "role", "type"]).or_else(|| {
            flags
                .iter()
                .map(|flag| flag.trim_start_matches('\\'))
                .find(|flag| folder_kind(flag) != "other")
                .map(str::to_string)
        });
        let kind = match kind.as_deref() {
            Some(kind) if !kind.eq_ignore_ascii_case("other") => folder_kind(kind),
            _ if folder_kind(&id) != "other" => folder_kind(&id),
            _ => folder_kind(&name),
        };
        if !folders.iter().any(|folder: &Folder| folder.id == id) {
            folders.push(Folder {
                id,
                name,
                kind: kind.to_string(),
            });
        }
    }
    Some(folders)
}

/// A letter the program answered in JSON: `{text, html, attachments}`. Keys
/// differ per version, and a header line before the object is skipped.
pub fn parse_read_json(stdout: &str) -> Option<Body> {
    let start = stdout.find(['{', '['])?;
    let value: serde_json::Value = serde_json::from_str(stdout[start..].trim()).ok()?;
    let map = match value {
        serde_json::Value::Object(map) => map,
        serde_json::Value::Array(items) => items
            .into_iter()
            .find_map(|item| item.as_object().cloned())?,
        _ => return None,
    };
    let mut sources = vec![&map];
    if let Some(letter) = map.get("message").and_then(serde_json::Value::as_object) {
        sources.push(letter);
    }
    let text = sources.iter().find_map(|source| {
        json_text(
            source,
            &[
                "text",
                "plain",
                "plainText",
                "plain_text",
                "bodyPlain",
                "body_plain",
                "body",
            ],
        )
    });
    let html = sources
        .iter()
        .find_map(|source| json_text(source, &["html", "htmlBody", "html_body"]));
    let attachments = sources
        .iter()
        .find_map(|source| {
            let files = json_attachments(source);
            (!files.is_empty()).then_some(files)
        })
        .unwrap_or_default();
    if text.is_none() && html.is_none() && attachments.is_empty() {
        return None;
    }
    Some(Body {
        text: text.unwrap_or_default(),
        html,
        attachments,
    })
}

fn json_text(map: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        map.get(*key)
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

/// `attachments` (or `files`, `parts`): names, sizes and types. A bare string
/// in the array is a file name.
fn json_attachments(map: &serde_json::Map<String, serde_json::Value>) -> Vec<Attachment> {
    let items = ["attachments", "files", "parts"]
        .iter()
        .find_map(|key| map.get(*key).and_then(serde_json::Value::as_array))
        .cloned()
        .unwrap_or_default();
    items
        .iter()
        .filter_map(|item| {
            let (name, size, mime) = match item {
                serde_json::Value::String(name) => (name.clone(), None, None),
                serde_json::Value::Object(map) => {
                    let name = ["name", "filename", "fileName", "file"]
                        .iter()
                        .find_map(|k| map.get(*k).and_then(serde_json::Value::as_str))
                        .unwrap_or("")
                        .to_string();
                    let size = ["size", "bytes", "octets", "fileSize"]
                        .iter()
                        .find_map(|k| map.get(*k).and_then(serde_json::Value::as_u64));
                    let mime = [
                        "mimeType",
                        "mime_type",
                        "mime",
                        "type",
                        "contentType",
                        "mediaType",
                    ]
                    .iter()
                    .find_map(|k| map.get(*k).and_then(serde_json::Value::as_str))
                    .map(str::to_string);
                    (name, size, mime)
                }
                _ => return None,
            };
            let name = name.trim().to_string();
            if name.is_empty() && size.is_none() && mime.is_none() {
                return None;
            }
            Some(Attachment {
                name: if name.is_empty() { "file".into() } else { name },
                size,
                mime,
            })
        })
        .collect()
}

/// `address \t list read send folders`, the desk's own action words. A line
/// without the tab is not a grant (a banner, a count) and is passed over.
pub fn parse_actions(stdout: &str) -> Result<Vec<Grant>, String> {
    let mut grants = Vec::new();
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') || !line.contains('\t') {
            continue;
        }
        let mut parts = line.splitn(2, '\t');
        let address = parts.next().unwrap_or("").trim();
        let actions = parts.next().unwrap_or("").trim();
        if !address.contains('@') {
            return Err("lucimail entity was not understood".into());
        }
        grants.push(Grant {
            address: address.to_string(),
            actions: actions
                .split_whitespace()
                .map(|action| action.trim_matches(',').to_ascii_lowercase())
                .filter(|action| !action.is_empty())
                .collect(),
        });
    }
    Ok(grants)
}

/// `address \t list read send folders`, the desk's own action names.
pub fn parse_grants(stdout: &str) -> Result<Vec<(String, Vec<String>)>, String> {
    Ok(parse_actions(stdout)?
        .into_iter()
        .map(|grant| (grant.address, mail_tools_for(&grant.actions)))
        .collect())
}

/// The Lucina tools one entity's action words unlock.
fn mail_tools_for(actions: &[String]) -> Vec<String> {
    let mut tools = Vec::new();
    for action in actions {
        match action.as_str() {
            "list" => tools.push("mail_list".into()),
            "read" => {
                tools.push("mail_read".into());
                tools.push("mail_attachment".into());
            }
            "send" => tools.push("mail_send".into()),
            "folders" => tools.push("mail_folders".into()),
            "mail_list" | "mail_read" | "mail_attachment" | "mail_send" | "mail_folders" => {
                tools.push(action.clone());
            }
            _ => {}
        }
    }
    tools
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
        if !line.contains('\t') && line.contains("is empty") {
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
    let id = parts.next()?.trim();
    if id.is_empty() || id.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(Listed {
        uid: uid_of(id),
        id: id.to_owned(),
        date: parts.next()?.to_owned(),
        from: parts.next()?.to_owned(),
        subject: parts.next()?.to_owned(),
    })
}

/// The uid a message id carries. A Microsoft Graph id is not a number and has none.
pub fn uid_of(id: &str) -> u64 {
    id.trim().parse().unwrap_or(0)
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
        assert_eq!(row.id, "34");
        assert_eq!(row.uid, 34);
        assert_eq!(row.from, "Tradera");
        assert_eq!(row.subject, "Næsten færdig!");
        // Surrounding blanks are not part of the id.
        let row = parse_list_line(" 34 \tWed\tTradera\tHi").unwrap();
        assert_eq!(row.id, "34");
    }

    #[test]
    fn a_graph_row_is_understood_although_its_id_is_not_a_number() {
        let out = "AAMkADJkZDQyLWM0MzQtNDM1Yy0A8wMDAtNjc1OWM3M2FmNTJiYgBGAAAAAAAJK\tdis\tAida\tDeadline\n\
                   43620\tdis\tBea\tRent\n";
        let rows = parse_list(out).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].id,
            "AAMkADJkZDQyLWM0MzQtNDM1Yy0A8wMDAtNjc1OWM3M2FmNTJiYgBGAAAAAAAJK"
        );
        assert_eq!(rows[0].uid, 0);
        assert_eq!(rows[0].subject, "Deadline");
        assert_eq!(rows[1].id, "43620");
        assert_eq!(rows[1].uid, 43620);
        assert!(parse_list_line("\tdis\tAida\tHi").is_none());
        // The subject is the rest of the line, tabs and all.
        let row = parse_list_line("43\tdis\tAida\ta\tsubject").unwrap();
        assert_eq!(row.subject, "a\tsubject");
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

    /// A LuciMail that writes down every argument it was given.
    fn fake_lucimail(tag: &str, script: &str) -> (Mailbox, PathBuf) {
        let dir = std::env::temp_dir().join(format!("lucimail-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-lucimail");
        std::fs::write(&bin, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&bin).unwrap().permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(&bin, p).unwrap();
        }
        (
            Mailbox {
                bin,
                dir: dir.clone(),
                ssh_host: None,
            },
            dir,
        )
    }

    fn seen(dir: &std::path::Path) -> String {
        std::fs::read_to_string(dir.join("seen")).unwrap_or_default()
    }

    const RECORD: &str = "for a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$LUCIMAIL_DIR/seen\"; done; printf -- '---\\n' >> \"$LUCIMAIL_DIR/seen\"";

    #[test]
    fn only_a_folder_that_is_a_name_reaches_the_program() {
        assert_eq!(safe_folder("  Junk  ").as_deref(), Some("Junk"));
        assert_eq!(
            safe_folder("[Gmail]/All Mail").as_deref(),
            Some("[Gmail]/All Mail")
        );
        assert_eq!(safe_folder("Sent Items").as_deref(), Some("Sent Items"));
        assert!(safe_folder("").is_none());
        assert!(safe_folder("-rf").is_none());
        assert!(safe_folder("../etc").is_none());
        assert!(safe_folder("inbox; reboot").is_none());
        assert!(safe_folder("inbox`id`").is_none());
        assert!(safe_folder("inbox$HOME").is_none());
        assert!(safe_folder(&"a".repeat(65)).is_none());
        assert!(is_default_folder("INbox"));
        assert!(!is_default_folder("junk"));
        assert_eq!(folder_kind("[Gmail]/Spam"), "junk");
        assert_eq!(folder_kind("Postsendt"), "sent");
        assert_eq!(folder_kind("Tilbud"), "promotions");
        assert_eq!(folder_kind("Arkiv"), "archive");
        assert_eq!(folder_kind("Projects"), "other");
    }

    #[test]
    fn a_folder_is_the_third_argument_and_the_inbox_is_not() {
        let (box_, dir) = fake_lucimail(
            "folder",
            &format!(
                "#!/bin/sh\n{RECORD}\nprintf '7\\tdate\\tAida\\tHi\\n' \nprintf '9\\tdate\\tBela\\tDeal\\n'\n"
            ),
        );
        let rows = box_.list("ada", 20).unwrap();
        assert_eq!(rows.len(), 2);
        box_.list_in("ada", 20, "Junk").unwrap();
        box_.list_in("ada", 20, "inbox").unwrap();
        assert_eq!(
            seen(&dir),
            "list\nada\n20\n---\nlist\nada\n20\nJunk\n---\nlist\nada\n20\n---\n"
        );
        assert!(box_.list_in("ada", 20, "junk; rm -r /").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_folder_is_not_an_unreadable_one() {
        assert!(parse_list("ada@example.com: the inbox is empty\n")
            .unwrap()
            .is_empty());
        assert!(parse_list("ada@example.com: junk is empty\n")
            .unwrap()
            .is_empty());
        // A subject that says so is still a row.
        assert_eq!(
            parse_list("7\tdate\tAida\tThe inbox is empty\n")
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn only_letters_newer_than_the_seen_uid_are_kept() {
        let rows = vec![
            Listed {
                id: "9".into(),
                uid: 9,
                date: String::new(),
                from: String::new(),
                subject: "new".into(),
            },
            Listed {
                id: "7".into(),
                uid: 7,
                date: String::new(),
                from: String::new(),
                subject: "old".into(),
            },
        ];
        assert_eq!(since_filter(rows.clone(), None).len(), 2);
        let newer = since_filter(rows.clone(), Some(8));
        assert_eq!(newer.len(), 1);
        assert_eq!(newer[0].subject, "new");
        assert!(since_filter(rows, Some(9)).is_empty());
    }

    #[test]
    fn a_graph_row_survives_a_cursor_that_only_counts_uids() {
        let graph = parse_list_line("AAMkADJkZDQyLWM0MzQ\tdis\tAida\tDeadline").unwrap();
        assert_eq!(graph.uid, 0);
        let rows = vec![
            graph,
            Listed {
                id: "7".into(),
                uid: 7,
                date: String::new(),
                from: String::new(),
                subject: "old".into(),
            },
        ];
        let kept = since_filter(rows, Some(43_620));
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "AAMkADJkZDQyLWM0MzQ");
    }

    #[test]
    fn a_json_letter_keeps_its_html_and_files() {
        let body = parse_read_json(
            r#"{"text":"hi","html":"<p>hi <b>there</b></p>","attachments":[{"name":"invoice.pdf","size":4187,"mimeType":"application/pdf"},"note.txt"]}"#,
        )
        .unwrap();
        assert_eq!(body.text, "hi");
        assert_eq!(body.html.as_deref(), Some("<p>hi <b>there</b></p>"));
        assert_eq!(body.attachments.len(), 2);
        assert_eq!(body.attachments[0].name, "invoice.pdf");
        assert_eq!(body.attachments[0].size, Some(4187));
        assert_eq!(body.attachments[0].mime.as_deref(), Some("application/pdf"));
        assert_eq!(body.attachments[1].name, "note.txt");
        // A header line before the object, and the body keys of another version.
        let body =
            parse_read_json("ada@example.com: 7\n{\"bodyPlain\":\"t\",\"htmlBody\":\"<p>t</p>\"}")
                .unwrap();
        assert_eq!(body.text, "t");
        assert_eq!(body.html.as_deref(), Some("<p>t</p>"));
        assert!(body.attachments.is_empty());
        assert!(parse_read_json("From: ada\n\njust text\n").is_none());
        assert!(parse_read_json("{}").is_none());
    }

    #[test]
    fn a_program_without_read_json_gives_the_text_and_nothing_else() {
        let (box_, dir) = fake_lucimail(
            "readjson",
            &format!(
                "#!/bin/sh\n{RECORD}\nif [ \"$1\" = read-json ]; then echo 'lucimail: unknown command: read-json' >&2; exit 1; fi\nprintf 'From: aida\\n\\nThe letter.\\n'\n"
            ),
        );
        let body = box_.read_body("ada", "7", "inbox").unwrap();
        assert_eq!(body.text, "From: aida\n\nThe letter.\n");
        assert_eq!(body.html, None);
        assert!(body.attachments.is_empty());
        assert_eq!(seen(&dir), "read-json\nada\n7\n---\nread\nada\n7\n---\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_answer_that_is_not_json_falls_back_to_the_text() {
        let (box_, dir) = fake_lucimail(
            "readplain",
            &format!(
                "#!/bin/sh\n{RECORD}\nif [ \"$1\" = read-json ]; then echo 'the letter as plain text'; exit 0; fi\nprintf 'The letter.\\n'\n"
            ),
        );
        let body = box_.read_body("ada", "7", "Junk").unwrap();
        assert_eq!(body.text, "The letter.\n");
        assert_eq!(body.html, None);
        // The folder went with the question, and the fallback reads the inbox.
        assert_eq!(
            seen(&dir),
            "read-json\nada\n7\nJunk\n---\nread\nada\n7\n---\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_json_letter_is_the_answer_and_the_text_is_not_read_again() {
        let (box_, dir) = fake_lucimail(
            "readjson-ok",
            &format!(
                "#!/bin/sh\n{RECORD}\nif [ \"$1\" = read ]; then exit 1; fi\nprintf '%s' '{{\"text\":\"hi\",\"html\":\"<p>hi</p>\"}}'\n"
            ),
        );
        let body = box_.read_body("ada", "7", "Sent").unwrap();
        assert_eq!(body.html.as_deref(), Some("<p>hi</p>"));
        assert_eq!(seen(&dir), "read-json\nada\n7\nSent\n---\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_graph_id_reaches_the_program_as_it_was_listed() {
        let (box_, dir) = fake_lucimail(
            "graphid",
            &format!("#!/bin/sh\n{RECORD}\nprintf '%s' '{{\"text\":\"the letter\"}}'\n"),
        );
        let id = "AAMkADJkZDQyLWM0MzQtNDM1Yy0hMDAwLTY3NTlmNmM0MzQy=";
        let body = box_.read_body("au810677", id, "inbox").unwrap();
        assert_eq!(body.text, "the letter");
        box_.read_id("au810677", " 43620 ").unwrap();
        assert_eq!(
            seen(&dir),
            format!("read-json\nau810677\n{id}\n---\nread\nau810677\n43620\n---\n")
        );
        assert!(box_.read_body("au810677", "two words", "inbox").is_err());
        assert!(box_.read_id("au810677", "").is_err());
        assert!(box_.read_id("au810677", "7\nread ada").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folders_are_names_flags_or_json() {
        let plain = parse_folders("LuciMail 0.1.0\nINBOX\nSent Items\nDrafts\nJunk\nNotes\n");
        assert_eq!(
            plain
                .iter()
                .map(|f| (f.id.as_str(), f.kind.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("INBOX", "inbox"),
                ("Sent Items", "sent"),
                ("Drafts", "drafts"),
                ("Junk", "junk"),
                ("Notes", "other"),
            ]
        );
        let flagged = parse_folders(
            "folders of ada@example.com:\nINBOX\t\\HasNoChildren\t\\Marked\nJunk\t12\t\\Junk\nTrash\t\\Noselect\nKilder\there and there\n",
        );
        assert_eq!(
            flagged
                .iter()
                .map(|f| (f.id.as_str(), f.name.as_str(), f.kind.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("INBOX", "INBOX", "inbox"),
                ("Junk", "Junk", "junk"),
                ("Kilder", "here and there", "other"),
            ]
        );
        let json = parse_folders(
            r#"[{"id":"inbox","name":"Inbox","specialUse":"\\Inbox"},{"name":"Trash","flags":["\\Noselect"]},{"id":"[Gmail]/Promotions"}]"#,
        );
        assert_eq!(
            json.iter()
                .map(|f| (f.id.as_str(), f.name.as_str(), f.kind.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("inbox", "Inbox", "inbox"),
                ("[Gmail]/Promotions", "[Gmail]/Promotions", "promotions"),
            ]
        );
        assert!(parse_folders("").is_empty());
        assert!(parse_folders("usage: lucimail folders <account>\n").is_empty());
    }

    #[test]
    fn a_program_without_folders_gives_the_six_we_know() {
        let (box_, dir) = fake_lucimail(
            "folders",
            &format!(
                "#!/bin/sh\n{RECORD}\necho 'lucimail: unknown command: folders' >&2\nexit 1\n"
            ),
        );
        let folders = box_.folder_list("ada");
        assert_eq!(
            folders
                .iter()
                .map(|f| (f.id.as_str(), f.name.as_str(), f.kind.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("inbox", "Inbox", "inbox"),
                ("sent", "Sent", "sent"),
                ("drafts", "Drafts", "drafts"),
                ("junk", "Junk", "junk"),
                ("promotions", "Promotions", "promotions"),
                ("trash", "Trash", "trash"),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_desk_lists_each_entity_and_its_grants() {
        let (box_, dir) = fake_lucimail(
            "entities",
            r#"#!/bin/sh
case "$1" in
  capabilities) echo "lucimail: unknown command: capabilities" >&2; exit 1 ;;
  entities) printf '%s\n' "LuciMail 0.1.0" "Personal  2" "Work  1" ;;
  entity)
    if [ "$2" = Personal ]; then
      printf 'gvitolocs@gmail.com\tlist read send\nada@example.com\tfolders\n'
    else
      printf 'bea@example.com\tlist\n'
    fi ;;
  *) printf '%s\n' "LuciMail 0.1.0" "gvitolocs  gvitolocs@gmail.com" ;;
esac
"#,
        );
        let entities = box_.entities().unwrap();
        assert_eq!(entities.len(), 2);
        assert_eq!(entities[0].name, "Personal");
        assert_eq!(entities[0].grants.len(), 2);
        assert_eq!(entities[0].grants[0].address, "gvitolocs@gmail.com");
        assert_eq!(
            entities[0].grants[0].actions,
            ["list".to_string(), "read".to_string(), "send".to_string()]
        );
        assert_eq!(entities[1].grants[0].address, "bea@example.com");
        let caps = box_.capabilities().unwrap();
        assert_eq!(caps.len(), 3);
        assert!(caps[0].allows("mail_attachment"));
        assert!(caps[1].allows("mail_folders"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_program_without_entities_has_an_empty_desk() {
        let (box_, dir) = fake_lucimail(
            "noentities",
            &format!(
                "#!/bin/sh\n{RECORD}\necho 'lucimail: unknown command: entities' >&2\nexit 1\n"
            ),
        );
        assert!(box_.entities().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            parse_actions("Personal  2\nada@example.com\tlist, read\n")
                .unwrap()
                .len(),
            1
        );
        assert!(parse_actions("ada\tlist\n").is_err());
    }
}
