//! The source says what the design note says (LA-C085).
//!
//! The behavioural tests can only catch what they thought of. This one reads the crate's own
//! `src/*.rs` — with each `#[cfg(test)]` module cut out, since tests are allowed to touch a temp
//! directory and to run nothing else — and refuses the calls that would break the promise: reading
//! the environment, reading the clock, starting a process, opening a socket, reading outside
//! `input.rs`, writing outside `output.rs`.

mod support;

use std::fs;
use support::*;

/// The code a module actually runs: everything before its test module.
fn shorn(path: &std::path::Path) -> String {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let bytes: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest: String = bytes[i..].iter().collect();
        if rest.starts_with("#[cfg(test)]") || rest.starts_with("#[cfg(all(test,") {
            // Skip to `mod`, then over the brace-balanced block.
            let Some(rel) = rest.find("mod") else { break };
            i += rel;
            let mut depth = 0usize;
            let mut started = false;
            while i < bytes.len() {
                match bytes[i] {
                    '{' => {
                        depth += 1;
                        started = true;
                    }
                    '}' => {
                        depth -= 1;
                        if started && depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn sources() -> Vec<std::path::PathBuf> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "rs").unwrap_or(false))
        .collect();
    files.sort();
    assert!(files.len() >= 8, "the crate has lost modules: {files:?}");
    files
}

/// Every banned call, with the modules allowed to make it.
const BAN: &[(&str, &[&str], &str)] = &[
    ("std::env::var", &[], "reading the environment"),
    ("env!(", &[], "reading a compile-time environment value"),
    ("std::time::SystemTime", &[], "reading the clock"),
    ("SystemTime::now", &[], "reading the clock"),
    ("Instant::now", &[], "reading the clock"),
    ("UNIX_EPOCH.elapsed", &[], "reading the clock"),
    ("chrono", &[], "a clock crate"),
    ("std::process::Command", &[], "starting another program"),
    ("Command::new", &[], "starting another program"),
    ("std::net::", &[], "opening a network socket"),
    ("TcpStream", &[], "opening a network socket"),
    ("UdpSocket", &[], "opening a network socket"),
    ("UnixStream", &[], "opening a socket"),
    ("std::os::unix::net", &[], "opening a socket"),
    ("std::fs::write", &["output.rs"], "writing a file"),
    ("File::create", &["output.rs"], "creating a file"),
    ("OpenOptions", &["output.rs"], "opening a file for writing"),
    ("create_dir", &["output.rs"], "making a directory"),
    ("std::fs::remove", &[], "deleting anything"),
    ("rename(", &[], "moving a file"),
    ("set_permissions", &[], "changing a file's modes"),
    (
        "std::fs::read",
        &["input.rs", "output.rs"],
        "reading a file",
    ),
    (
        "read_dir",
        &["input.rs", "output.rs"],
        "listing a directory",
    ),
    (
        "read_to_string",
        &["input.rs", "output.rs"],
        "reading a file",
    ),
    ("File::open", &["input.rs", "output.rs"], "opening a file"),
    ("std::io::stdin", &[], "reading a pipe"),
    ("std::io::stdout", &["main.rs"], "writing the terminal"),
    ("std::io::stderr", &["main.rs"], "writing the terminal"),
    ("println!", &["main.rs"], "writing the terminal"),
    ("eprintln!", &["main.rs"], "writing the terminal"),
];

#[test]
fn no_module_uses_a_call_the_nightly_is_forbidden() {
    for path in sources() {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let code = shorn(&path);
        for (needle, allowed, why) in BAN {
            if !code.contains(needle) {
                continue;
            }
            assert!(
                allowed.iter().any(|a| *a == name),
                "{name} does {why} ({needle}), which the nightly must never do"
            );
        }
    }
}

#[test]
fn main_writes_nothing_and_reads_nothing_itself() {
    // Only the two funnels touch the disk: `input` for the records, `output` for what is written.
    let code = shorn(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs"));
    assert!(
        !has(&code, "std::fs::"),
        "main.rs touches the filesystem directly"
    );
    assert!(!has(&code, "File::"), "main.rs opens a file itself");
}

#[test]
fn the_reader_names_only_keys_that_hold_metadata() {
    // `input.rs` keeps one allowlist of the JSON keys it takes. Nothing in it may be a field that
    // holds what a run *said*: the reader's promise, written down where it can be checked.
    let code = shorn(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/input.rs"));
    let start = code
        .find("pub const READ:")
        .expect("input.rs no longer states what it reads");
    let rest = &code[start..];
    let end = rest.find("];").expect("the READ list is unterminated");
    let list = &rest[..end];
    assert!(
        list.len() > 200,
        "the READ list is too short to be the allowlist: {list}"
    );
    for forbidden in [
        "note",
        "result_excerpt",
        "reason",
        "snippet",
        "title",
        "transcript",
        "prompt",
        "message",
        "stdout",
        "stderr",
        "workspace",
        "repo",
        "spec",
        "spec_path",
        "dir",
        "session",
        "session_id",
        "annotation",
        "raw",
        "where",
        "branch",
        "cmd",
        "ran_cmd",
        "writer",
        "email",
        "owner",
        "looks",
        "changed",
    ] {
        // Key segments, not substrings: `diffgate.refused` is a gate flag, and it is the token match
        // that keeps `diffgate.report.snippet` out of the list.
        for entry in list.split(',').map(|e| e.trim().trim_matches('"')) {
            let Some((_, key)) = entry.split_once(':') else {
                continue;
            };
            for token in key
                .split(|c| ".[] ()".contains(c))
                .filter(|t| !t.is_empty())
            {
                assert!(
                    token != forbidden,
                    "the READ list reads {forbidden:?} ({entry}): a field holding what a run said"
                );
            }
        }
    }
    // And the list says which files it may open, and which it may never.
    assert!(
        code.contains("status.json") && code.contains("jobs.json") && code.contains("ids.jsonl"),
        "input.rs no longer names the three records it reads"
    );
    assert!(
        code.contains("spec.md") && code.contains("never"),
        "input.rs no longer states which files it must not open"
    );
}

#[test]
fn the_writer_is_the_only_path_out() {
    let code = shorn(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/output.rs"));
    assert!(
        code.contains("starts_with") || code.contains("component"),
        "output.rs no longer checks that a relative path stays inside the root"
    );
    assert!(
        code.contains("\"..\""),
        "output.rs no longer refuses a path that climbs out of --out"
    );
}

#[test]
fn no_where_in_the_crate_is_there_a_todo_left() {
    let mut left = Vec::new();
    for path in sources() {
        let code = shorn(&path);
        for needle in ["todo!", "unimplemented!"] {
            if has(&code, needle) {
                left.push(format!("{}: {}", path.display(), needle));
            }
        }
    }
    assert!(left.is_empty(), "the crate is unfinished: {left:?}");
}
