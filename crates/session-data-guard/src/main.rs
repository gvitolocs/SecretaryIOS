//! `session-data-guard diff <base> <head>` · `tree <rev>` · `watch --repo --state`.
//!
//! Exit codes, as the gate and the timer read them: 0 nothing hit, 1 a rule hit, 2 the
//! check could not run.

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Parser, Subcommand};
use session_data_guard::git::Repo;
use session_data_guard::{report, watch};

#[derive(Parser)]
#[command(
    name = "session-data-guard",
    about = "The check that the owner's session data never lands on GitHub"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// The lines two commits added, scanned (`git diff --unified=0 <base> <head>`).
    Diff {
        /// What to scan from: a commit, or `HEAD` for the working tree.
        base: String,
        /// What to scan to.
        head: String,
        /// The repository to ask.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Every tracked line at a revision.
    Tree {
        /// The revision, e.g. `origin/main`.
        rev: String,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Fetch, scan what the remote has that the state file has not, report it once.
    Watch {
        /// The repository to fetch and scan.
        #[arg(long)]
        repo: PathBuf,
        /// Where the seen `(branch, commit)` pairs live.
        #[arg(long)]
        state: PathBuf,
    },
}

fn main() {
    let cli = Cli::parse();
    let code = match cli.command {
        Command::Diff { base, head, repo } => between(&repo, &base, &head),
        Command::Tree { rev, repo } => at(&repo, &rev),
        Command::Watch { repo, state } => watch_run(&repo, &state),
    };
    std::process::exit(code);
}

fn between(repo: &Path, base: &str, head: &str) -> i32 {
    match scan_diff(repo, base, head) {
        Ok(hits) => report::report(&hits),
        Err(e) => report::failure("the diff could not be scanned", &e),
    }
}

fn at(repo: &Path, rev: &str) -> i32 {
    match scan_tree(repo, rev) {
        Ok(hits) => report::report(&hits),
        Err(e) => report::failure("the tree could not be scanned", &e),
    }
}

fn scan_diff(repo: &Path, base: &str, head: &str) -> Result<Vec<session_data_guard::Hit>> {
    let r = Repo::new(repo);
    let added = r.diff_added(base, head)?;
    Ok(r.scan(head, &added))
}

fn scan_tree(repo: &Path, rev: &str) -> Result<Vec<session_data_guard::Hit>> {
    Repo::new(repo).tree_hits(rev)
}

fn watch_run(repo: &Path, state: &Path) -> i32 {
    let mut cfg = watch::Config::from_env();
    cfg.repo = repo.to_path_buf();
    cfg.state = state.to_path_buf();
    match watch::run(&cfg) {
        // A hit is a report the timer made, not a unit that failed: the quiet
        // timeline line is the alert. Exit 1 still says so to whoever runs it by hand.
        Ok(0) => report::EXIT_CLEAN,
        Ok(_) => report::EXIT_HIT,
        Err(e) => report::failure("the watch tick failed", &e),
    }
}
