//! The profiles the owner opened, newest first, kept server side in a 0600 file.

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

const MAX_RECENT: usize = 30;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RecentEntry {
    pub username: String,
    pub full_name: String,
    /// The Instagram CDN URL of the profile picture (signed again on every read).
    pub pic_cdn: Option<String>,
    pub verified: bool,
    /// Private when last opened (entries written before 2026-11-01 have none: public).
    #[serde(default)]
    pub private: bool,
    pub opened_at: i64,
}

pub struct Recent {
    path: PathBuf,
    entries: Mutex<Vec<RecentEntry>>,
    /// The one writer of the file: taken with the list still locked, and the list back before the
    /// disk is touched, so the files land in the order the list had them (IGB-10).
    disk: Mutex<()>,
}

impl Recent {
    pub fn open(path: PathBuf) -> Recent {
        // A file that cannot be read is kept aside where it can still be looked at (IGB-04); a
        // list of names the owner typed is worth starting over.
        let entries =
            crate::cache::read_state::<Vec<RecentEntry>>(&path, "recent").unwrap_or_else(|e| {
                tracing::warn!(error = %e, "instagram: the recent list starts empty");
                Vec::new()
            });
        Recent {
            path,
            entries: Mutex::new(entries),
            disk: Mutex::new(()),
        }
    }

    pub fn list(&self) -> Vec<RecentEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn add(&self, entry: RecentEntry) {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|e| e.username != entry.username);
        g.insert(0, entry);
        g.truncate(MAX_RECENT);
        let bytes = serde_json::to_vec(&*g);
        // The file lock is taken while the list is still held, so two changes reach the file in the
        // order they reached the list; the list's lock goes before the disk is touched (IGB-10).
        let _d = self.disk.lock().unwrap_or_else(|e| e.into_inner());
        drop(g);
        self.save(&bytes);
    }

    pub fn remove(&self, username: &str) {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|e| e.username != username);
        let bytes = serde_json::to_vec(&*g);
        let _d = self.disk.lock().unwrap_or_else(|e| e.into_inner());
        drop(g);
        self.save(&bytes);
    }

    /// The bytes of a list already complete, written under the file lock its caller holds.
    fn save(&self, bytes: &Result<Vec<u8>, serde_json::Error>) {
        let Ok(bytes) = bytes else {
            return;
        };
        if let Err(e) = crate::cache::write_private_atomic(&self.path, bytes) {
            tracing::warn!(error = %e, "instagram: the recent list was not written");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(u: &str, t: i64) -> RecentEntry {
        RecentEntry {
            username: u.into(),
            full_name: String::new(),
            pic_cdn: None,
            verified: false,
            private: false,
            opened_at: t,
        }
    }

    #[test]
    fn newest_first_deduplicated_capped_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("recent.json");
        let r = Recent::open(p.clone());
        for i in 0..40 {
            r.add(e(&format!("u{i}"), i));
        }
        r.add(e("u5", 99));
        let l = r.list();
        assert_eq!(l.len(), MAX_RECENT);
        assert_eq!(l[0].username, "u5");
        assert_eq!(l.iter().filter(|x| x.username == "u5").count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(Recent::open(p).list(), l);
    }
}
