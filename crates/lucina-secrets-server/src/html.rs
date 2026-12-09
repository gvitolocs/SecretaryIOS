//! `GET /`: one plain page saying the vault is up and how the backup is doing.
//!
//! It exists so a human can point a browser at the port and see the state
//! without a client. Nothing on it is secret: counts, names and timestamps
//! only — and a project name is user input, so it is escaped on the way in.

use crate::model::Project;

/// One line of the projects list.
fn project_line(p: &Project) -> String {
    let backup = match &p.backup_project_id {
        Some(id) => format!("backup {}", esc(&short(id))),
        None => "no backup".to_string(),
    };
    format!("<li><b>{}</b> <span>{}</span></li>", esc(&p.name), backup)
}

/// At most this many characters of an id, so the page stays a line or two.
fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

/// HTML-escape text that came from outside.
pub fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// What the page says. Every field is safe to print.
#[derive(Debug, Clone)]
pub struct Page {
    pub service: String,
    pub version: String,
    pub projects: Vec<Project>,
    pub secrets: usize,
    pub identities: usize,
    pub backup_configured: bool,
    pub backup_url: Option<String>,
    pub last_synced_at: Option<String>,
    pub pending: usize,
    pub last_error: Option<String>,
    pub uptime_secs: u64,
}

impl Page {
    /// The whole document. Self-contained: no script, no stylesheet, no image
    /// — a status page that cannot fetch anything is a status page that works
    /// on a machine whose network is down.
    pub fn render(&self) -> String {
        let backup = if !self.backup_configured {
            "<p class=off>No backup vault configured. Everything lives here only.</p>".to_string()
        } else if self.pending == 0 {
            format!(
                "<p class=ok>Backup {} in sync{}.</p>",
                esc(self.backup_url.as_deref().unwrap_or("")),
                match &self.last_synced_at {
                    Some(at) => format!(" — last write {}", esc(at)),
                    None => String::new(),
                }
            )
        } else {
            format!(
                "<p class=warn>{} change(s) waiting to reach the backup{}.</p>",
                self.pending,
                match &self.last_error {
                    Some(e) => format!(" — {}", esc(e)),
                    None => String::new(),
                }
            )
        };
        let list = if self.projects.is_empty() {
            "<p class=off>The vault is empty.</p>".to_string()
        } else {
            format!(
                "<ul>{}</ul>",
                self.projects.iter().map(project_line).collect::<String>()
            )
        };
        format!(
            "<!doctype html>\n<html lang=en>\n<meta charset=utf-8>\n\
             <meta name=viewport content=\"width=device-width,initial-scale=1\">\n\
             <title>LucinaSecrets</title>\n<style>{CSS}</style>\n\
             <h1>LucinaSecrets</h1>\n\
             <p>{version} — {projects} project(s), {secrets} secret(s), \
             {identities} machine identit(y|ies) — up {up}.</p>\n{backup}\n{list}\n\
             <p class=off>Secrets are encrypted at rest and never shown here.</p>\n",
            version = esc(&self.version),
            projects = self.projects.len(),
            secrets = self.secrets,
            identities = self.identities,
            up = human_secs(self.uptime_secs),
            backup = backup,
            list = list,
        )
    }
}

/// `9h 4m`, `3d 2h`, `45s`.
fn human_secs(secs: u64) -> String {
    if secs < 60 {
        return format!("{secs}s");
    }
    if secs < 86_400 {
        return format!("{}h {}m", secs / 3600, secs % 3600 / 60);
    }
    format!("{}d {}h", secs / 86_400, secs % 86_400 / 3600)
}

const CSS: &str = "body{font:16px/1.5 ui-monospace,Menlo,monospace;margin:2rem auto;\
max-width:40rem;padding:0 1rem;color:#1b1b1b;background:#fbfbf9}\
h1{font-size:1.3rem;letter-spacing:.02em}ul{padding-left:1.2rem}li span{color:#666}\
.ok{color:#1c6b3c}.warn{color:#a05a00}.off{color:#666;font-size:.9rem}";

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Page {
        Page {
            service: "lucinasecrets".into(),
            version: "0.1.0".into(),
            projects: Vec::new(),
            secrets: 0,
            identities: 1,
            backup_configured: false,
            backup_url: None,
            last_synced_at: None,
            pending: 0,
            last_error: None,
            uptime_secs: 0,
        }
    }

    fn project(name: &str, backup: Option<&str>) -> Project {
        Project {
            id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            name: name.into(),
            slug: "lucina".into(),
            environments: crate::model::default_environments(),
            backup_project_id: backup.map(str::to_string),
            created_at: String::new(),
        }
    }

    #[test]
    fn it_is_a_plain_page_about_the_vault() {
        let mut p = page();
        p.projects = vec![project("Lucina", Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"))];
        p.secrets = 4;
        p.uptime_secs = 3_725;
        let html = p.render();
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("<title>LucinaSecrets</title>"));
        assert!(html.contains("1 project(s), 4 secret(s)"), "{html}");
        assert!(html.contains("1h 2m"), "{html}");
        assert!(html.contains("Lucina"), "{html}");
        assert!(html.contains("backup bbbbbbbb"), "{html}");
        assert!(!html.contains("bbbbbbbbbbbbbbbbbbbb"), "ids are shortened");
        assert!(html.contains("No backup vault configured"));
        assert!(!html.contains("<script"), "no script on a status page");
        assert!(html.contains("never shown here"));
    }

    #[test]
    fn the_backup_line_says_whats_waiting() {
        let mut p = page();
        p.backup_configured = true;
        p.backup_url = Some("https://secrets.example".into());
        p.last_synced_at = Some("2026-12-09T00:00:00.000Z".into());
        let html = p.render();
        assert!(html.contains("in sync"), "{html}");
        assert!(html.contains("last write 2026-12-09T00:00:00.000Z"));
        assert!(!html.contains("waiting"));

        p.pending = 2;
        p.last_error = Some("the backup answered HTTP 503".into());
        let html = p.render();
        assert!(html.contains("2 change(s) waiting"), "{html}");
        assert!(html.contains("HTTP 503"), "{html}");
    }

    #[test]
    fn an_empty_vault_says_so() {
        let html = page().render();
        assert!(html.contains("0 project(s)"), "{html}");
        assert!(html.contains("The vault is empty"));
    }

    #[test]
    fn names_cannot_write_markup() {
        let mut p = page();
        p.projects = vec![project("<script>alert(1)</script>", None)];
        let html = p.render();
        assert!(!html.contains("<script>"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
        assert_eq!(esc(r#"a&b<c>d"e"#), "a&amp;b&lt;c&gt;d&quot;e");
        assert_eq!(esc("plain"), "plain");
    }

    #[test]
    fn uptimes_are_readable() {
        assert_eq!(human_secs(0), "0s");
        assert_eq!(human_secs(59), "59s");
        assert_eq!(human_secs(60), "0h 1m");
        assert_eq!(human_secs(3_725), "1h 2m");
        assert_eq!(human_secs(86_400), "1d 0h");
        assert_eq!(human_secs(93_780), "1d 2h");
    }
}
