//! What each secret is for: names and words, never values.
//!
//! Two sources, merged by [`merged`]: the owner's `[purposes]` in secrets.toml (wins), and the
//! file of purposes recorded when he saves a secret through a `secret_request` card (the card's
//! reason, plus where it was saved). Lucina's secrets status lists them ("for: …"), so she knows
//! what she holds and why. A text that looks like a value is never kept.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const PURPOSE_CHARS: usize = 300;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Purpose {
    pub purpose: String,
    /// `project / environment / folder` it was saved in.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub place: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub saved_at: String,
}

/// One line, at most [`PURPOSE_CHARS`]; `None` when empty or when it looks like it holds a value.
pub fn clean(text: &str) -> Option<String> {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty()
        || !crate::redact::detect(&t).is_empty()
        || crate::redactor().redact(&t).as_ref() != t
    {
        return None;
    }
    if t.chars().count() > PURPOSE_CHARS {
        let mut cut: String = t.chars().take(PURPOSE_CHARS).collect();
        cut.push('…');
        return Some(cut);
    }
    Some(t)
}

pub fn load(path: &Path) -> BTreeMap<String, Purpose> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Keep `purpose` for `name` (replacing an older one). `Ok(false)`: nothing kept, see [`clean`].
pub fn record(
    path: &Path,
    name: &str,
    purpose: &str,
    place: &str,
    saved_at: &str,
) -> std::io::Result<bool> {
    let Some(purpose) = clean(purpose) else {
        return Ok(false);
    };
    let mut all = load(path);
    all.insert(
        name.to_owned(),
        Purpose {
            purpose,
            place: place.to_owned(),
            saved_at: saved_at.to_owned(),
        },
    );
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(&all).map_err(std::io::Error::other)?;
    // A temp name unique to this process and call, so concurrent writes never
    // share one file and clobber each other's rename.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let stem = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("secret-purposes.json");
    let tmp = path.with_file_name(format!("{stem}.{}.{}.tmp", std::process::id(), seq));
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

/// Name -> purpose: recorded ones, then the owner's `[purposes]` over them.
pub fn merged(config: &BTreeMap<String, String>, path: Option<&Path>) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = path
        .map(load)
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| (k, v.purpose))
        .collect();
    for (k, v) in config {
        if let Some(v) = clean(v) {
            out.insert(k.clone(), v);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_purpose_is_words_not_a_value() {
        assert_eq!(
            clean("  LucinaMail sign-in\n for au810677 "),
            Some("LucinaMail sign-in for au810677".into())
        );
        assert_eq!(clean(""), None);
        assert_eq!(
            clean("token ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
            None
        );
        assert!(clean(&"x ".repeat(400)).unwrap().ends_with('…'));
    }

    #[test]
    fn recorded_purposes_persist_and_the_owner_wins() {
        let dir = std::env::temp_dir().join(format!("lucina-purpose-{}", std::process::id()));
        let file = dir.join("secret-purposes.json");
        assert!(record(
            &file,
            "AU_UNI_PASSWORD",
            "AU Microsoft sign-in (au810677)",
            "lucina / prod / /",
            "t"
        )
        .unwrap());
        assert!(!record(
            &file,
            "X",
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "",
            ""
        )
        .unwrap());
        let all = load(&file);
        assert_eq!(all["AU_UNI_PASSWORD"].place, "lucina / prod / /");
        assert!(!all.contains_key("X"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let mut cfg = BTreeMap::new();
        cfg.insert("AU_UNI_PASSWORD".to_owned(), "owner words".to_owned());
        cfg.insert(
            "Lucina_all_pw".to_owned(),
            "Lucina's own accounts".to_owned(),
        );
        let m = merged(&cfg, Some(&file));
        assert_eq!(m["AU_UNI_PASSWORD"], "owner words");
        assert_eq!(m["Lucina_all_pw"], "Lucina's own accounts");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_status_says_what_a_secret_is_for() {
        let s = crate::store::SecretStatus {
            name: "Lucina_all_pw".into(),
            reference: "secret://lucina/prod#Lucina_all_pw".into(),
            set: true,
            used_by: vec![],
            version: None,
            last_rotated: None,
            last_used: None,
            last_used_by: None,
            refused: None,
        };
        let mut p = BTreeMap::new();
        p.insert("Lucina_all_pw".to_owned(), "mylucina20 Gmail".to_owned());
        let text =
            crate::status::status_text_with(crate::reveal::Lang::En, "lucina/prod/", &[s], &p);
        assert!(text.contains("for: mylucina20 Gmail"), "{text}");
    }
}
