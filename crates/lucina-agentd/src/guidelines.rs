//! The one shared guideline text every agent agentd starts is given (LA-C082).
//!
//! The text is `docs/agent-guidelines.md` read from the **trunk** of the repo the agent works
//! in — never from the working tree and never from the branch the agent itself works on, so a
//! run cannot loosen the rules it is handed ([`Found`] says what the trunk had to say). The
//! trunk is what [`trunks::resolve`] decides, read through [`Trunk::base_ref`] first (what a
//! merge lands on) and then through the local branch of that name, for a checkout whose remote
//! has never been fetched.
//!
//! Nothing here can fail or delay a turn: no repo, no trunk, no file, an unreadable one or an
//! empty one is no guidelines at all, and a file past [`CAP`] is not injected either — the run
//! is only told, in its timeline and in the log.
//!
//! [`hash`] is the version a run saw, kept on the agent record so a later job can count the
//! runs that saw each one. The seam that uses this module is [`crate::manager`].

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::trunks::{self, Trunk};

/// Where the text lives in the repo, on its trunk.
pub const FILE: &str = "docs/agent-guidelines.md";

/// The largest text that is ever injected. A block this long is a prefix of every prompt of the
/// session, and a run that could write a bigger one could bury its own task in it.
pub const CAP: usize = 4096;

/// How long the trunk read may take before the turn is started without it.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// What the trunk of the agent's repo had to say about guidelines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// The text to inject, its surrounding whitespace cut.
    Text(String),
    /// The file is `bytes` long: over [`CAP`], so nothing is injected and the run is noted.
    Oversized(usize),
    /// Nothing to inject: no repo, no trunk, no file, an empty file, a read that failed or took
    /// too long. The turn goes ahead exactly as it did before this text existed.
    Nothing,
}

/// The block `text` becomes: everything the provider is told before the fork's history and the
/// prompt themselves.
pub fn wrap(text: &str) -> String {
    format!("<guidelines>\n{text}\n</guidelines>\n\n")
}

/// The version of an injected text: the first twelve hex characters of its sha256.
pub fn hash(text: &str) -> String {
    let hex: String = Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    hex.chars().take(12).collect()
}

/// The guidelines for an agent working in `cwd`, read off its repo's trunk.
///
/// `git` is a child process, so the read runs on the blocking pool, and it is given
/// [`READ_TIMEOUT`]: a turn is never delayed for a guideline problem, so a read that does not
/// answer in time leaves [`Found::Nothing`] and the turn starts without it.
pub async fn load(cwd: &Path) -> Found {
    let dir = cwd.to_path_buf();
    let shown = dir.display().to_string();
    let read = tokio::task::spawn_blocking(move || read(&dir));
    match tokio::time::timeout(READ_TIMEOUT, read).await {
        Ok(Ok(found)) => found,
        // A spawn that was cancelled or panicked, and a read too slow, both mean the same to
        // the turn: this repo has nothing to say.
        _ => {
            tracing::warn!("guidelines: {FILE} could not be read from the trunk of {shown}");
            Found::Nothing
        }
    }
}

/// The trunk reads, in the order they are tried: the trunk as its remote carries it, then the
/// local branch of the same name. The agent's own branch is never among them.
fn refs(trunk: &Trunk) -> Vec<String> {
    let base = trunk.base_ref();
    match &trunk.remote {
        Some(_) => vec![base, trunk.branch.clone()],
        None => vec![base],
    }
}

fn read(cwd: &Path) -> Found {
    let Some(trunk) = trunks::resolve(cwd) else {
        return Found::Nothing;
    };
    for r in refs(&trunk) {
        let Some(bytes) = show(&trunk, &r) else {
            continue;
        };
        if bytes.len() > CAP {
            return Found::Oversized(bytes.len());
        }
        let Ok(text) = String::from_utf8(bytes) else {
            tracing::warn!("guidelines: {} in {r} is not text: nothing injected", FILE);
            return Found::Nothing;
        };
        let text = text.trim();
        return if text.is_empty() {
            Found::Nothing
        } else {
            Found::Text(text.to_string())
        };
    }
    Found::Nothing
}

/// `git show <ref>:<FILE>` in the trunk's checkout: the blob's bytes, `None` when that ref or
/// the file in it is not there. A local read: nothing here touches the network.
fn show(trunk: &Trunk, r: &str) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(&trunk.root)
        .arg("show")
        .arg(format!("{r}:{FILE}"))
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_block_is_the_text_between_the_tags() {
        assert_eq!(
            wrap("Be concise."),
            "<guidelines>\nBe concise.\n</guidelines>\n\n"
        );
    }

    /// A later job counts runs by this string, so it is a length and a shape, not a debug dump.
    #[test]
    fn the_version_is_twelve_hex_characters() {
        let h = hash("Be concise.");
        assert_eq!(h.len(), 12);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(
            h,
            hash("Be concise."),
            "the same text always the same version"
        );
        assert_ne!(
            h,
            hash("Be concise. And nothing more."),
            "and a different text a different one"
        );
    }
}
