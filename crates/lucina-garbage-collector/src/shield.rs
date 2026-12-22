//! The live-process and path-safety shield.
//!
//! Deleting a build directory that a running `cargo` is writing to does not just lose a rebuild: it
//! makes the compile fail in a way that looks like a broken toolchain, and it can strand a `.tmp`
//! lock. Deleting a directory that holds a running agent's `cwd` takes its whole workspace. So every
//! candidate is put through the shield first: a path is dropped when a live process holds it or
//! anything inside it (cwd, executable, open descriptor), when a live process names it exactly (an
//! argv entry), when it is a symlink (whose target we do not own), when it carries git metadata, or
//! when it sits inside a protected root.
//!
//! `/proc` is read best-effort. A process can exit between listing and reading, and another user's
//! descriptors are unreadable without root; both are expected, and neither is a reason to skip the
//! rest of the tree.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// Upper bound on the descriptors read from one process: a leaked or busy service must not turn the
/// scan into an unbounded walk.
const MAX_FDS_PER_PID: usize = 4096;

/// How specific an active path must be (`/` counts as one component) before it shields everything
/// below it: `/home/nez/Projects/.worktrees` and deeper are working directories, `/tmp` is not.
const SUBTREE_SHIELD_MIN_DEPTH: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShieldDecision {
    Allowed,
    Protected(String),
}

impl ShieldDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, ShieldDecision::Allowed)
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            ShieldDecision::Allowed => None,
            ShieldDecision::Protected(r) => Some(r),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ActiveShield {
    /// Absolute, canonical paths a live process *holds*: its cwd, its executable, the targets of its
    /// open descriptors. What sits inside one of these is being worked on.
    held: BTreeSet<PathBuf>,
    /// Absolute paths a live process only *names*: an argv entry. A program that mentions a directory
    /// (`bwrap --bind /home/nez/.local/bin`, `find /home/nez/scratch`) has not taken possession of
    /// everything in it, and on this host a long-lived sandbox would otherwise freeze a whole
    /// directory of the sweep forever. The name itself is still off limits, and so is any directory
    /// that contains it.
    named: BTreeSet<PathBuf>,
    /// Roots that are never a candidate and never a candidate's parent.
    protected: Vec<PathBuf>,
}

impl ActiveShield {
    /// Reads every process this user may see in `/proc`.
    pub fn from_proc() -> Self {
        let mut held = BTreeSet::new();
        let mut named = BTreeSet::new();
        let me = std::process::id();
        let procs = match fs::read_dir("/proc") {
            Ok(entries) => entries,
            Err(_) => return Self::from_paths(&[], &[]),
        };
        for entry in procs.flatten() {
            let name = entry.file_name();
            let pid: u32 = match name.to_string_lossy().parse() {
                Ok(pid) => pid,
                Err(_) => continue,
            };
            if pid == me {
                continue;
            }
            let dir = entry.path();
            // cwd and exe are readlinks: already canonical, and the strongest signal there is.
            for link in ["cwd", "exe"] {
                if let Ok(target) = fs::read_link(dir.join(link)) {
                    insert_path(&mut held, &target);
                }
            }
            if let Ok(cmdline) = fs::read(dir.join("cmdline")) {
                for arg in cmdline.split(|b| *b == 0) {
                    if arg.is_empty() {
                        continue;
                    }
                    let text = String::from_utf8_lossy(arg);
                    if !text.starts_with('/') {
                        continue;
                    }
                    // An argument is only a filesystem claim if the object is there to be in use.
                    let path = Path::new(&*text);
                    if fs::symlink_metadata(path).is_ok() {
                        insert_path(&mut named, path);
                    }
                }
            }
            // Open descriptors: a writer with `/tmp/x.log` in hand owns that path, and a compiler
            // holding a file under a target directory means that target is not idle.
            if let Ok(fds) = fs::read_dir(dir.join("fd")) {
                for (n, fd) in fds.flatten().enumerate() {
                    if n >= MAX_FDS_PER_PID {
                        break;
                    }
                    if let Ok(target) = fs::read_link(fd.path()) {
                        insert_path(&mut held, &target);
                    }
                }
            }
        }
        // The same path can be argued about and held open; only the stronger claim is kept.
        let named: BTreeSet<PathBuf> = named.difference(&held).cloned().collect();
        Self {
            held,
            named,
            protected: Vec::new(),
        }
    }

    /// A shield that treats every given path as one a process holds: the deterministic constructor the
    /// tests and the callers with no `/proc` use. Where the two claims are known separately, use
    /// [`ActiveShield::from_claims`].
    pub fn from_paths(active_paths: &[PathBuf], protected_roots: &[PathBuf]) -> Self {
        Self::from_claims(&[], active_paths, protected_roots)
    }

    /// The two claim sets, kept apart: `named` paths are argued about, `held` paths are inhabited.
    pub fn from_claims(
        named_paths: &[PathBuf],
        held_paths: &[PathBuf],
        protected_roots: &[PathBuf],
    ) -> Self {
        let mut named = BTreeSet::new();
        for p in named_paths {
            insert_path(&mut named, p);
        }
        let mut held = BTreeSet::new();
        for p in held_paths {
            insert_path(&mut held, p);
        }
        // A path can be both: the stronger claim is the one that counts.
        let named: BTreeSet<PathBuf> = named.difference(&held).cloned().collect();
        let mut protected: Vec<PathBuf> = protected_roots
            .iter()
            .map(|p| canonical_or_lexical(p))
            .collect();
        protected.sort();
        Self {
            held,
            named,
            protected,
        }
    }

    /// The same shield, with `roots` added to the protected set: how a caller merges the config's
    /// protected paths into a read of `/proc` without flattening the two kinds of process claim.
    pub fn with_protected(mut self, roots: &[PathBuf]) -> Self {
        for root in roots {
            let root = canonical_or_lexical(root);
            if !self.protected.contains(&root) {
                self.protected.push(root);
            }
        }
        self.protected.sort();
        self
    }

    pub fn empty() -> Self {
        Self::default()
    }

    /// Every path a live process references, either way.
    pub fn active_paths(&self) -> Vec<PathBuf> {
        self.held.iter().chain(self.named.iter()).cloned().collect()
    }

    pub fn protected_roots(&self) -> &[PathBuf] {
        &self.protected
    }

    /// The one question a collector asks before it schedules anything.
    pub fn check_path(&self, candidate: &Path) -> ShieldDecision {
        let meta = fs::symlink_metadata(candidate);
        if meta
            .as_ref()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            return ShieldDecision::Protected("candidate is a symlink".to_string());
        }
        // A directory that holds a `.git` entry is a repository root: history is not a candidate, even
        // though the path is not itself under `.git`. (`carries_git_metadata` below catches a path that
        // lies *inside* a `.git`; this catches the checkout that owns one.)
        if meta.map(|m| m.is_dir()).unwrap_or(false)
            && candidate.join(".git").symlink_metadata().is_ok()
        {
            return ShieldDecision::Protected("a git repository root".to_string());
        }
        let path = canonical_or_lexical(candidate);
        if carries_git_metadata(&path) {
            return ShieldDecision::Protected("contains git metadata".to_string());
        }
        for root in &self.protected {
            if path.starts_with(root) {
                return ShieldDecision::Protected(format!(
                    "inside protected root {}",
                    root.display()
                ));
            }
            // The reverse: a protected root below the candidate would be deleted with it.
            if root.starts_with(&path) {
                return ShieldDecision::Protected(format!(
                    "holds protected root {}",
                    root.display()
                ));
            }
        }
        for live in &self.held {
            if live == &path {
                return ShieldDecision::Protected(format!(
                    "in use by a live process ({})",
                    live.display()
                ));
            }
            if path.starts_with(live) {
                // The subtree direction is gated on specificity. A process whose cwd is `/`, `$HOME`
                // or `/tmp` is not using everything below it, and shielding those would silence the
                // whole sweep forever (this host runs a service with cwd `/`). A path that deep is a
                // working directory, and what sits below it is being worked on.
                if live.components().count() >= SUBTREE_SHIELD_MIN_DEPTH {
                    return ShieldDecision::Protected(format!(
                        "inside a path a live process holds ({})",
                        live.display()
                    ));
                }
            }
            if live.starts_with(&path) {
                return ShieldDecision::Protected(format!(
                    "holds a path a live process is using ({})",
                    live.display()
                ));
            }
        }
        // A name in an argv is a claim on that object, not on what lies beside it: the equality and the
        // ancestor direction still apply, the subtree direction does not. Without this split, this
        // host's sandbox (PID 1, `bwrap --bind … ~/.local/bin`) would hold every rollback copy in
        // `~/.local/bin` hostage for as long as the session lives.
        for live in &self.named {
            if live == &path {
                return ShieldDecision::Protected(format!(
                    "named by a live process ({})",
                    live.display()
                ));
            }
            if live.starts_with(&path) {
                return ShieldDecision::Protected(format!(
                    "holds a path a live process named ({})",
                    live.display()
                ));
            }
        }
        ShieldDecision::Allowed
    }
}

fn insert_path(set: &mut BTreeSet<PathBuf>, path: &Path) {
    // Sockets, pipes and deleted files are not disk claims.
    let text = path.to_string_lossy();
    if text.starts_with('(') || text.contains("://") || text.ends_with(" (deleted)") {
        return;
    }
    if !path.is_absolute() {
        return;
    }
    set.insert(canonical_or_lexical(path));
}

/// `.git` is history: never a candidate, at any depth (a worktree's `.git` is a file, its objects
/// live below the directory one).
fn carries_git_metadata(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::Normal(name) if name == ".git"))
}

/// Prefer the kernel's idea of the path so `..`, symlinks in parents and `./` cannot hide a match;
/// fall back to a lexical absolute form when the object is already gone.
fn canonical_or_lexical(path: &Path) -> PathBuf {
    match fs::canonicalize(path) {
        Ok(real) => real,
        Err(e) if e.kind() == ErrorKind::NotFound => lexical_absolute(path),
        Err(_) => lexical_absolute(path),
    }
}

fn lexical_absolute(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    let mut out = PathBuf::new();
    for c in absolute.components() {
        match c {
            Component::ParentDir => {
                if !out.pop() {
                    return absolute;
                }
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_path_shields_itself_its_parents_and_its_children() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Deep enough that the subtree gate is not what is under test here, whatever TMPDIR is.
        let live = dir.path().join("work/repo/src/target");
        fs::create_dir_all(&live).expect("mkdir");
        fs::create_dir_all(live.join("debug/deps")).expect("mkdir deeper");
        let shield = ActiveShield::from_paths(std::slice::from_ref(&live), &[]);

        assert!(!shield.check_path(&live).is_allowed());
        // descendant: the file cargo has open
        let child = live.join("debug/deps/thing-1.rmeta");
        fs::create_dir_all(child.parent().expect("parent")).expect("mkdir");
        fs::write(&child, b"x").expect("write");
        assert!(!shield.check_path(&child).is_allowed());
        // ancestor: wiping it would wipe the live directory with it
        assert!(!shield.check_path(dir.path()).is_allowed());
        // a sibling is nobody's business
        let sibling = dir.path().join("other/target");
        fs::create_dir_all(&sibling).expect("mkdir");
        assert!(
            shield.check_path(&sibling).is_allowed(),
            "{:?}",
            shield.check_path(&sibling)
        );
    }

    #[test]
    fn protected_roots_block_themselves_their_contents_and_their_parents() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = dir.path().join("secrets");
        fs::create_dir_all(secrets.join("keys")).expect("mkdir");
        let shield = ActiveShield::from_paths(&[], std::slice::from_ref(&secrets));

        assert!(!shield.check_path(&secrets).is_allowed());
        assert!(!shield.check_path(&secrets.join("keys/id")).is_allowed());
        // Deleting the home would take the protected root with it.
        assert!(!shield.check_path(dir.path()).is_allowed());
        let unrelated = dir.path().join("scratch/target");
        fs::create_dir_all(&unrelated).expect("mkdir");
        assert!(shield.check_path(&unrelated).is_allowed());
    }

    #[test]
    fn symlinks_are_never_deletable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let victim = dir.path().join("real");
        fs::create_dir_all(&victim).expect("mkdir");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&victim, &link).expect("symlink");
        let shield = ActiveShield::empty();
        let d = shield.check_path(&link);
        assert_eq!(d.reason(), Some("candidate is a symlink"));
        assert!(shield.check_path(&victim).is_allowed());
    }

    #[test]
    fn git_metadata_is_never_a_candidate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let objects = dir.path().join("repo/.git/objects");
        fs::create_dir_all(&objects).expect("mkdir");
        fs::create_dir_all(dir.path().join("repo/src")).expect("mkdir src");
        let shield = ActiveShield::empty();
        assert!(!shield
            .check_path(&dir.path().join("repo/.git"))
            .is_allowed());
        assert!(!shield.check_path(&objects).is_allowed());
        // A directory that *owns* a `.git` is a repository root, not build output (finding N10): the
        // checkout itself is off limits, not only the paths under its `.git`.
        let repo = dir.path().join("repo");
        let root = shield.check_path(&repo);
        assert_eq!(root.reason(), Some("a git repository root"));
        // But a sibling directory with no `.git` of its own is still fair game.
        assert!(shield.check_path(&dir.path().join("repo/src")).is_allowed());
    }

    #[test]
    fn a_plain_directory_without_a_git_is_allowed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let plain = dir.path().join("scratch/target");
        fs::create_dir_all(&plain).expect("mkdir");
        let shield = ActiveShield::empty();
        assert!(
            shield.check_path(&plain).is_allowed(),
            "{:?}",
            shield.check_path(&plain)
        );
    }

    #[test]
    fn a_missing_candidate_is_not_blocked_by_being_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let shield = ActiveShield::empty();
        assert!(shield
            .check_path(&dir.path().join("gone/target"))
            .is_allowed());
    }

    #[test]
    fn paths_are_compared_resolving_dots_and_parent_dirs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let live = dir.path().join("a/target");
        fs::create_dir_all(&live).expect("mkdir");
        let shield = ActiveShield::from_paths(std::slice::from_ref(&live), &[]);
        let same_via_dotdot = dir.path().join("b/../a/target");
        assert!(!shield.check_path(&same_via_dotdot).is_allowed());
    }

    #[test]
    fn a_hub_directory_does_not_shield_its_whole_subtree() {
        // The gate is a component count, so the fixture is built to a known count: a tempdir's own
        // depth depends on `$TMPDIR` (this host keeps scratch under `$HOME/scratch/tmp`, six
        // components deep) and would settle the question instead of the rule.
        let hub = path_at_depth(SUBTREE_SHIELD_MIN_DEPTH - 1);
        let working = path_at_depth(SUBTREE_SHIELD_MIN_DEPTH);
        let shield = ActiveShield::from_paths(std::slice::from_ref(&hub), &[]);

        assert!(
            !shield.check_path(&hub).is_allowed(),
            "the live directory itself is never a candidate"
        );
        assert!(
            shield.check_path(&hub.join("repo/target")).is_allowed(),
            "a shell sitting in a hub must not freeze the sweep: {:?}",
            shield.check_path(&hub.join("repo/target"))
        );

        // One component deeper it is a working directory, and what is inside it is being worked on.
        let shield = ActiveShield::from_paths(std::slice::from_ref(&working), &[]);
        assert!(!shield.check_path(&working.join("debug")).is_allowed());
        assert!(
            !shield.check_path(&hub).is_allowed(),
            "the hub holds the live path, so it is not a candidate either"
        );
    }

    /// An absolute path with exactly `depth` components, `/` counting as one.
    fn path_at_depth(depth: usize) -> PathBuf {
        let mut path = PathBuf::from("/");
        for n in 1..depth {
            path.push(format!("lvl{n}"));
        }
        path
    }

    /// This host keeps a sandbox alive whose argv names `~/.local/bin` (`bwrap --bind …`), and another
    /// whose descriptor table holds a script inside it. A mention is not a working directory: read as
    /// one, it holds every rollback copy in that directory hostage for the life of the session.
    #[test]
    fn a_path_an_argv_only_names_does_not_freeze_its_neighbours() {
        let named = path_at_depth(SUBTREE_SHIELD_MIN_DEPTH);
        let beside = named.join("tool.bak-20260101T000000Z-pre-aaa");
        let shield = ActiveShield::from_claims(std::slice::from_ref(&named), &[], &[]);

        assert!(
            shield.check_path(&beside).is_allowed(),
            "a file beside a named directory is nobody's work: {:?}",
            shield.check_path(&beside)
        );
        assert!(
            !shield.check_path(&named).is_allowed(),
            "the named directory itself is still off limits"
        );
        assert!(
            !shield
                .check_path(&path_at_depth(SUBTREE_SHIELD_MIN_DEPTH - 1))
                .is_allowed(),
            "and neither is a directory that contains it"
        );

        // The same path held open rather than mentioned: now what is inside it is being worked on.
        let held = ActiveShield::from_claims(&[], std::slice::from_ref(&named), &[]);
        assert!(
            !held.check_path(&beside).is_allowed(),
            "a descriptor on the directory claims its contents"
        );
    }

    /// The point of `from_proc` is that it reflects the processes actually running *now* — a fixture
    /// cannot prove that, and the old test only asked whether `/proc` existed, which it always does here
    /// and so asserted nothing. Instead: run a real child whose `cwd` is a fresh directory and confirm the
    /// shield refuses to sweep that directory. The tautology is gone, and the live read is exercised.
    #[test]
    fn reading_proc_shields_a_real_childs_working_directory() {
        use std::process::{Command, Stdio};

        let dir = tempfile::tempdir().expect("tempdir");
        let mut child = Command::new("sleep")
            .arg("30")
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();

        // The child must be in `/proc` with its cwd set before the shield can see it: poll rather than
        // assume a scheduling order, but keep it short — `sleep` is already resident.
        let mut seen = false;
        let mut reason = String::new();
        for _ in 0..100 {
            let shield = ActiveShield::from_proc();
            if let ShieldDecision::Protected(r) = shield.check_path(dir.path()) {
                seen = true;
                reason = r;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        // Reap the child whatever the assertion below decides.
        let _ = child.kill();
        let _ = child.wait();

        assert!(
            seen,
            "the shield never saw PID {pid} working in {}",
            dir.path().display()
        );
        assert!(
            reason.contains("live process"),
            "unexpected reason: {reason}"
        );
    }

    #[test]
    fn reading_proc_never_fails() {
        // Best-effort: a host without procfs, or a process that vanishes mid-read, must not raise. The
        // call itself is the assertion — it returns a shield (possibly empty) and does not panic.
        let shield = ActiveShield::from_proc();
        let _paths = shield.active_paths();
    }
}
