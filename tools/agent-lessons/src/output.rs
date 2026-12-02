//! The nightly's only writer (LA-C085).
//!
//! Every byte `agent-lessons` produces goes through [`Out::write`], and every name it is given is
//! resolved under the `--out` root: a name that would escape it — absolute, empty, `.`, `..`, or a
//! control character — is refused before it reaches the filesystem. `tests/read_only.rs` proves the
//! consequence on a corpus whose input tree is read-only: the run succeeds and nothing but `--out`
//! is different afterwards.
//!
//! Proposal directory names are written by this crate, never taken from a record, and each one still
//! passes through [`slug`], so no name can carry a separator even if a rule is later reworded.

use std::fs;
use std::path::{Path, PathBuf};

/// The one directory this tool may write under.
#[derive(Debug, Clone)]
pub struct Out {
    root: PathBuf,
}

impl Out {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Make sure the root exists. Creating it is the only thing done outside a write.
    pub fn prepare(&self) -> Result<(), String> {
        fs::create_dir_all(self.root()).map_err(|e| {
            format!(
                "cannot write the output directory {}: {e}",
                self.root().display()
            )
        })
    }

    /// The path a relative name would land on, and `None` when it would not land under the root.
    fn resolve(&self, rel: &str) -> Option<PathBuf> {
        if rel.is_empty() || rel.starts_with('/') {
            return None;
        }
        let mut path = self.root.clone();
        for part in rel.split('/') {
            let ok = !part.is_empty()
                && part != "."
                && part != ".."
                && !part.contains('\\')
                && !part.chars().any(|c| (c as u32) < 0x20 || c == '/');
            if !ok {
                return None;
            }
            path.push(part);
        }
        (path.starts_with(&self.root)).then_some(path)
    }

    /// Write `text` at `rel`, creating the directories above it. Refuses any name that escapes.
    pub fn write(&self, rel: &str, text: &str) -> Result<(), String> {
        let path = self
            .resolve(rel)
            .ok_or_else(|| format!("refused a write outside the output directory: {rel:?}"))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// The directories directly under a relative name, sorted, for the report to say which proposal
    /// directories exist that this run did not raise. A root that is not there has none.
    pub fn dirs(&self, rel: &str) -> Vec<String> {
        let Some(dir) = self.resolve(rel) else {
            return Vec::new();
        };
        let mut names = Vec::new();
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    if let Some(name) = entry.file_name().to_str() {
                        names.push(name.to_string());
                    }
                }
            }
        }
        names.sort();
        names
    }
}

/// A name `lane` or the ledger uses, made safe to be a directory name: lower case, and only
/// letters, digits, `-` and `_`. Anything else becomes `-`, and runs of them collapse.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static N: AtomicUsize = AtomicUsize::new(0);

    /// A scratch directory under the system temp dir, unique to this test.
    fn scratch(tag: &str) -> PathBuf {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "agent-lessons-out-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("the scratch directory is created");
        dir
    }

    #[test]
    fn a_name_is_written_under_the_root_it_was_given() {
        let root = scratch("write");
        let out = Out::new(&root);
        out.prepare().expect("the root is created");
        out.write("report-2026-12-01.md", "# nightly\n")
            .expect("writes");
        out.write("proposals/la-x/proposal.md", "text")
            .expect("nested writes");
        assert_eq!(
            fs::read_to_string(root.join("report-2026-12-01.md")).expect("there"),
            "# nightly\n"
        );
        assert!(root.join("proposals/la-x/proposal.md").is_file());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn nothing_that_would_leave_the_root_is_written() {
        let root = scratch("escape");
        let out = Out::new(&root.join("out"));
        out.prepare().expect("the root is created");
        let escaped = fs::canonicalize(root.join("out")).expect("canonical");
        for bad in [
            "",
            "/etc/passwd",
            "..",
            "../outside.md",
            "a/../../b",
            "./x",
            "x/./y",
            "..\\x",
            "a//b",
            "a/",
            "\u{7}bell",
        ] {
            assert!(out.write(bad, "no").is_err(), "wrote {bad:?}");
        }
        // And the run left exactly nothing behind beyond its own root.
        let mut seen = Vec::new();
        walk(&escaped, &mut seen);
        assert!(seen.is_empty(), "the refusal still wrote: {seen:?}");
        assert!(!root.join("outside.md").exists());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_missing_root_is_created_and_an_absent_directory_has_no_proposals() {
        let root = scratch("prepare");
        let out = Out::new(&root.join("deep/nested"));
        assert!(out.dirs("proposals").is_empty(), "nothing exists yet");
        out.prepare().expect("prepare creates it");
        assert!(out.root().is_dir());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn dirs_lists_the_directories_below_a_name_and_nothing_else() {
        let root = scratch("dirs");
        let out = Out::new(&root);
        out.prepare().expect("root");
        out.write("proposals/zebra/proposal.md", "z").expect("z");
        out.write("proposals/alpha/proposal.md", "a").expect("a");
        out.write("proposals/notes.md", "not a directory")
            .expect("n");
        assert_eq!(
            out.dirs("proposals"),
            vec!["alpha".to_string(), "zebra".to_string()]
        );
        assert_eq!(out.dirs("nowhere"), Vec::<String>::new());
        assert_eq!(
            out.dirs(".."),
            Vec::<String>::new(),
            "a listing never leaves the root"
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_name_from_a_record_cannot_carry_a_path() {
        assert_eq!(slug("deep-lucina"), "deep-lucina");
        assert_eq!(slug("LA-R193"), "la-r193");
        assert_eq!(slug("qwen 3 coder"), "qwen-3-coder");
        assert_eq!(slug("../../etc/passwd"), "etc-passwd");
        assert_eq!(slug("a\\b/c"), "a-b-c");
        assert_eq!(slug("  spaced  "), "spaced");
        assert_eq!(slug("héllo"), "h-llo");
        assert_eq!(slug("##"), "");
        assert_eq!(slug(""), "");
        assert!(!slug("a/../../b").contains('/'));
    }

    fn walk(dir: &Path, seen: &mut Vec<PathBuf>) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, seen);
                } else {
                    seen.push(path);
                }
            }
        }
    }
}
