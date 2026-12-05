//! The fixture every integration test needs: a throwaway repository with a remote,
//! and a fake decisions API on loopback. Nothing here touches the network beyond
//! 127.0.0.1, and every path is under `tempfile` (so under `$TMPDIR`, which the
//! runner sets to `$HOME/scratch/tmp`).

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

/// A repository, its bare `origin` beside it and the directory holding both.
pub struct Fixture {
    pub root: tempfile::TempDir,
    pub origin: PathBuf,
    pub work: PathBuf,
}

impl Fixture {
    /// `git init --bare` for the remote, `git init` for the checkout, with the
    /// remote already added and an empty first commit to stand on.
    pub fn new() -> Self {
        let root = tempfile::tempdir().expect("a scratch directory");
        let origin = root.path().join("origin.git");
        let work = root.path().join("work");
        std::fs::create_dir_all(&origin).expect("the bare origin");
        std::fs::create_dir_all(&work).expect("the work directory");
        git(&origin, &["init", "--bare", "--initial-branch=main", "."]);
        git(&work, &["init", "--initial-branch=main", "."]);
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        seed(&work, "README.md", "a repository\n");
        git(&work, &["push", "-u", "origin", "main"]);
        Self { root, origin, work }
    }

    /// Write a file, commit it and push it. Returns the commit sha.
    pub fn commit(&self, path: &str, content: &str) -> String {
        let sha = self.commit_local(path, content);
        self.push("HEAD");
        sha
    }

    /// Write a file and commit it, leaving it unpushed.
    pub fn commit_local(&self, path: &str, content: &str) -> String {
        seed(&self.work, path, content);
        git(&self.work, &["rev-parse", "HEAD"]).trim().to_owned()
    }

    /// Commit what is staged and push the branch.
    pub fn push(&self, refspec: &str) -> String {
        git(&self.work, &["push", "origin", refspec]);
        git(&self.work, &["rev-parse", "HEAD"]).trim().to_owned()
    }

    pub fn delete_branch(&self, name: &str) {
        git(&self.work, &["push", "origin", "--delete", name]);
    }

    /// Start at `name`, whether or not it is already here: a branch the remote
    /// dropped can come back, and the local one often outlives it.
    pub fn on_branch(&self, name: &str) {
        git(&self.work, &["checkout", "-B", name]);
    }

    /// Put `sha` back on the remote under `refname`, as it stands in this repository.
    pub fn push_back(&self, refname: &str, sha: &str) {
        git(
            &self.work,
            &["push", "--force", "origin", &format!("{sha}:{refname}")],
        );
    }

    pub fn head(&self) -> String {
        git(&self.work, &["rev-parse", "HEAD"]).trim().to_owned()
    }

    pub fn path(&self) -> &Path {
        &self.work
    }
}

fn seed(work: &Path, path: &str, content: &str) {
    let full = work.join(path);
    if let Some(dir) = full.parent() {
        std::fs::create_dir_all(dir).expect("the file's directory");
    }
    std::fs::write(&full, content).expect("writing the file");
    git(work, &["add", "--", path]);
    git(work, &["commit", "-m", &format!("add {path}")]);
}

/// `git -C <dir> <args>`, with an identity that comes from nowhere but these lines.
pub fn git(dir: &Path, args: &[&str]) -> String {
    git_with(dir, &[], args)
}

fn git_with(dir: &Path, config: &[String], args: &[&str]) -> String {
    let mut c = Command::new("git");
    c.arg("-c")
        .arg("core.quotePath=false")
        .arg("-c")
        .arg("user.name=session-data-guard")
        .arg("-c")
        .arg("user.email=guard@example.test")
        .arg("-c")
        .arg("commit.gpgsign=false");
    for cfg in config {
        c.arg("-c").arg(cfg);
    }
    c.arg("-C").arg(dir).args(args);
    let out = c.output().expect("git is on the path");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A loopback HTTP server that answers any POST with 200 and keeps the bodies.
pub struct FakeApi {
    pub url: String,
    pub seen: Arc<Mutex<Vec<String>>>,
}

impl FakeApi {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().expect("the local address").port();
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if let Some(body) = serve(stream) {
                    sink.lock().expect("the request log").push(body);
                }
            }
        });
        Self {
            url: format!("http://127.0.0.1:{port}/api/secretary/decisions"),
            seen,
        }
    }

    pub fn bodies(&self) -> Vec<String> {
        self.seen.lock().expect("the request log").clone()
    }
}

/// Read one request, answer 200, hand back its body.
fn serve(mut stream: TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; length];
    if length > 0 {
        reader.read_exact(&mut body).ok()?;
    }
    let _ = stream.write_all(
        b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{}",
    );
    let _ = stream.flush();
    String::from_utf8(body).ok()
}
