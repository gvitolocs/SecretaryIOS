//! Git, run so the owner's git settings can't change what agentd reads: no colors, no
//! external diff or textconv, unquoted paths, fixed `a/` `b/` prefixes. Reads don't
//! take optional locks (`GIT_OPTIONAL_LOCKS=0`), so they never fight an agent's git.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

const TIMEOUT: Duration = Duration::from_secs(120);

pub struct Out {
    pub ok: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// `git -C dir <args>` with the fixed settings above.
pub async fn run_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<Out, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args([
            "-c",
            "core.quotePath=false",
            "-c",
            "color.ui=false",
            "-c",
            "diff.noprefix=false",
            "-c",
            "diff.mnemonicPrefix=false",
        ])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = tokio::time::timeout(TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("git {} timed out", args.first().unwrap_or(&"")))?
        .map_err(|e| format!("cannot run git: {e}"))?;
    Ok(Out {
        ok: out.status.success(),
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
    })
}

pub async fn run(dir: &Path, args: &[&str]) -> Result<Out, String> {
    run_env(dir, args, &[]).await
}

/// stdout (trimmed) when git succeeds.
pub async fn read(dir: &Path, args: &[&str]) -> Option<String> {
    match run(dir, args).await {
        Ok(o) if o.ok => Some(o.stdout.trim().to_string()),
        _ => None,
    }
}

/// stdout when git succeeds, else its error text.
pub async fn must(dir: &Path, args: &[&str]) -> Result<String, String> {
    let o = run(dir, args).await?;
    if o.ok {
        Ok(o.stdout)
    } else {
        Err(if o.stderr.is_empty() {
            format!("git {} failed", args.join(" "))
        } else {
            o.stderr
        })
    }
}

/// What a directory is, from git's point of view.
#[derive(Debug, Clone, Default)]
pub struct Info {
    pub is_git: bool,
    /// The checkout's top directory.
    pub toplevel: Option<PathBuf>,
    /// The main working tree, when this is a linked worktree.
    pub main_root: Option<PathBuf>,
    pub branch: Option<String>,
    pub head: Option<String>,
}

impl Info {
    pub fn kind(&self) -> lucina_agents::worktree_guard::Kind {
        use lucina_agents::worktree_guard::Kind;
        match (self.is_git, &self.main_root) {
            (false, _) => Kind::Directory,
            (true, Some(_)) => Kind::Worktree,
            (true, None) => Kind::LocalCheckout,
        }
    }

    /// The repository's main working tree (itself for a main checkout).
    pub fn repo_root(&self) -> Option<&Path> {
        self.main_root.as_deref().or(self.toplevel.as_deref())
    }
}

pub async fn info(dir: &Path) -> Info {
    let Some(toplevel) = read(dir, &["rev-parse", "--show-toplevel"]).await else {
        return Info::default();
    };
    let toplevel = PathBuf::from(toplevel);
    let common = read(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await
    .map(PathBuf::from);
    let main = common.map(|c| {
        if c.file_name().is_some_and(|n| n == ".git") {
            c.parent().map(Path::to_path_buf).unwrap_or(c)
        } else {
            c
        }
    });
    let main_root = main.filter(|m| canon(m) != canon(&toplevel));
    Info {
        is_git: true,
        branch: read(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await,
        head: read(dir, &["rev-parse", "--verify", "--quiet", "HEAD"]).await,
        toplevel: Some(toplevel),
        main_root,
    }
}

/// Fast zero-subprocess branch lookup by reading `<gitdir>/HEAD` directly.
/// Returns `None` when `dir` is missing or not inside a git checkout, `Some(Some(branch))`
/// when `HEAD` points to `refs/heads/<branch>`, and `Some(None)` on detached HEAD.
pub fn fast_branch(dir: &Path) -> Option<Option<String>> {
    if !dir.is_dir() {
        return None;
    }
    let git_dir = resolve_git_dir(dir)?;
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = head.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(branch) = trimmed.strip_prefix("ref: refs/heads/") {
        let branch = branch.trim();
        return if branch.is_empty() {
            Some(None)
        } else {
            Some(Some(branch.to_owned()))
        };
    }
    Some(None)
}

fn resolve_git_dir(start: &Path) -> Option<PathBuf> {
    for ancestor in start.ancestors() {
        let dot_git = ancestor.join(".git");
        let Ok(meta) = std::fs::symlink_metadata(&dot_git) else {
            continue;
        };
        if meta.is_dir() {
            return Some(dot_git);
        }
        if meta.is_file() {
            let content = std::fs::read_to_string(&dot_git).ok()?;
            let first = content.lines().next()?.trim();
            let raw = first.strip_prefix("gitdir:")?.trim();
            if raw.is_empty() {
                return None;
            }
            let p = Path::new(raw);
            return Some(if p.is_absolute() {
                p.to_path_buf()
            } else {
                ancestor.join(p)
            });
        }
    }
    None
}

pub fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// wt's `default_branch`: origin's HEAD, else main or master, else the current branch.
pub async fn default_branch(repo: &Path) -> Option<String> {
    if let Some(b) = read(
        repo,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    )
    .await
    {
        return Some(b.trim_start_matches("origin/").to_string());
    }
    for b in ["main", "master"] {
        if read(
            repo,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{b}"),
            ],
        )
        .await
        .is_some()
        {
            return Some(b.to_string());
        }
    }
    read(repo, &["branch", "--show-current"])
        .await
        .filter(|b| !b.is_empty())
}

pub async fn branch_exists(repo: &Path, branch: &str) -> bool {
    read(
        repo,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .await
    .is_some()
}

/// The full ref a base name resolves to: a local branch, else `origin/<name>`, else
/// any ref git accepts.
pub async fn resolve_ref(repo: &Path, name: &str) -> Option<String> {
    for candidate in [
        format!("refs/heads/{name}"),
        format!("refs/remotes/origin/{name}"),
    ] {
        if read(repo, &["show-ref", "--verify", "--quiet", &candidate])
            .await
            .is_some()
        {
            return Some(candidate);
        }
    }
    if let Some(full) = read(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--symbolic-full-name",
            name,
        ],
    )
    .await
    .filter(|s| !s.is_empty())
    {
        return Some(full);
    }
    read(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{name}^{{commit}}"),
        ],
    )
    .await
}

pub async fn is_dirty(dir: &Path) -> bool {
    match read(dir, &["status", "--porcelain", "--untracked-files=normal"]).await {
        Some(s) => !s.is_empty(),
        None => true,
    }
}

/// Worktrees of the repository with their checked-out branch.
pub async fn worktrees(repo: &Path) -> Vec<(PathBuf, Option<String>)> {
    let Some(out) = read(repo, &["worktree", "list", "--porcelain"]).await else {
        return Vec::new();
    };
    let mut list = Vec::new();
    let mut path: Option<PathBuf> = None;
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            if let Some(prev) = path.take() {
                list.push((prev, None));
            }
            path = Some(PathBuf::from(p));
        } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
            if let Some(p) = path.take() {
                list.push((p, Some(b.to_string())));
            }
        }
    }
    if let Some(p) = path {
        list.push((p, None));
    }
    list
}

/// `(ahead, behind)` of HEAD against `base`.
pub async fn ahead_behind(dir: &Path, base: &str) -> Option<(u64, u64)> {
    let s = read(
        dir,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("HEAD...{base}"),
        ],
    )
    .await?;
    let mut it = s.split_whitespace();
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

/// What is under way in a checkout (`rebase`, `merge`, `cherry-pick`, `revert`, `bisect`), if
/// anything: HEAD and the tree don't mean what they usually do until it ends.
pub async fn in_progress(dir: &Path) -> Option<&'static str> {
    let git_dir = PathBuf::from(read(dir, &["rev-parse", "--absolute-git-dir"]).await?);
    [
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("BISECT_LOG", "bisect"),
    ]
    .iter()
    .find(|(file, _)| git_dir.join(file).exists())
    .map(|(_, what)| *what)
}

/// Seconds since git last changed this checkout (its index or HEAD).
pub async fn idle_secs(dir: &Path) -> Option<u64> {
    let git_dir = PathBuf::from(read(dir, &["rev-parse", "--absolute-git-dir"]).await?);
    ["index", "HEAD"]
        .iter()
        .filter_map(|f| {
            std::fs::metadata(git_dir.join(f))
                .ok()?
                .modified()
                .ok()?
                .elapsed()
                .ok()
        })
        .map(|d| d.as_secs())
        .min()
}

/// Every commit of `branch` is already on `base`.
pub async fn merged_into(dir: &Path, branch: &str, base: &str) -> bool {
    matches!(run(dir, &["merge-base", "--is-ancestor", branch, base]).await, Ok(o) if o.ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_branch_reads_repo_worktree_detached_and_missing() {
        let root = tempfile::tempdir().unwrap();

        // Missing path -> None
        assert_eq!(fast_branch(&root.path().join("does-not-exist")), None);

        // Plain non-git directory -> None
        let plain = root.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(fast_branch(&plain), None);

        // Standard .git directory on a branch (including nested subdirectory)
        let repo = root.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("sub/dir")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feat/fast-list\n").unwrap();
        assert_eq!(fast_branch(&repo), Some(Some("feat/fast-list".into())));
        assert_eq!(
            fast_branch(&repo.join("sub/dir")),
            Some(Some("feat/fast-list".into()))
        );

        // Detached HEAD -> Some(None)
        std::fs::write(
            repo.join(".git/HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        assert_eq!(fast_branch(&repo), Some(None));

        // Linked worktree with absolute gitdir pointer
        let wt_git = repo.join(".git/worktrees/wt-abs");
        let wt_abs = root.path().join("wt-abs");
        std::fs::create_dir_all(&wt_git).unwrap();
        std::fs::create_dir_all(&wt_abs).unwrap();
        std::fs::write(wt_git.join("HEAD"), "ref: refs/heads/wt-branch\n").unwrap();
        std::fs::write(
            wt_abs.join(".git"),
            format!("gitdir: {}\n", wt_git.display()),
        )
        .unwrap();
        assert_eq!(fast_branch(&wt_abs), Some(Some("wt-branch".into())));

        // Linked worktree with relative gitdir pointer
        let wt_rel_git = repo.join(".git/worktrees/wt-rel");
        let wt_rel = root.path().join("wt-rel");
        std::fs::create_dir_all(&wt_rel_git).unwrap();
        std::fs::create_dir_all(&wt_rel).unwrap();
        std::fs::write(wt_rel_git.join("HEAD"), "ref: refs/heads/rel-branch\n").unwrap();
        std::fs::write(
            wt_rel.join(".git"),
            "gitdir: ../repo/.git/worktrees/wt-rel\n",
        )
        .unwrap();
        assert_eq!(fast_branch(&wt_rel), Some(Some("rel-branch".into())));
    }
}
