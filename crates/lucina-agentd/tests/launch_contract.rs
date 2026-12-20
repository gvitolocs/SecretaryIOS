//! The create contract Lucina's chat and jobs send: string labels, camelCase,
//! and `service:lucina` as a real caller. A boolean label is the 422 the iOS
//! chat used to hit.

mod common;

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

use common::Daemon;
use serde_json::{json, Value};

fn http(
    socket: &Path,
    method: &str,
    path: &str,
    origin: Option<&str>,
    body: Option<&Value>,
) -> (u16, Value, String) {
    let mut s = UnixStream::connect(socket).unwrap();
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(o) = origin {
        req.push_str(&format!("X-Lucina-Origin: {o}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(&body);
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let (head, rest) = raw.split_once("\r\n\r\n").unwrap();
    let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
    let text = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        rest.split_once("\r\n")
            .map(|(_, r)| r.rsplit_once("\r\n0\r\n").map(|(b, _)| b).unwrap_or(r))
            .unwrap_or("")
            .to_string()
    } else {
        rest.to_string()
    };
    let text = text.trim().to_string();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::Null),
        text,
    )
}

#[test]
fn boolean_label_is_422_and_string_label_from_lucina_is_accepted() {
    let d = Daemon::start();
    let cwd = d.dir.path().join("scratch");
    std::fs::create_dir_all(&cwd).unwrap();
    let (status, body, text) = http(
        &d.socket(),
        "POST",
        "/agents",
        Some("service:lucina"),
        Some(&json!({
            "provider": "mock",
            "cwd": cwd,
            "prompt": "lucina mock write result.txt=ok",
            "title": "bad labels",
            "labels": {"from": "lucina", "act": true}
        })),
    );
    assert_eq!(status, 422, "{status} {text} {body}");
    assert!(
        text.contains("boolean")
            || text.contains("string")
            || text.contains("invalid")
            || text.contains("Failed"),
        "{text}"
    );

    let (status, body, text) = http(
        &d.socket(),
        "POST",
        "/agents",
        Some("service:lucina"),
        Some(&json!({
            "provider": "mock",
            "model": "e2e-fast-stream",
            "cwd": cwd,
            "prompt": "lucina mock write result.txt=ok",
            "title": "good labels",
            "labels": {
                "from": "lucina",
                "act": "true",
                "lucina.system": "true",
                "lucina.browser": "true"
            },
            "queue": true,
            "browser": true
        })),
    );
    assert_eq!(status, 200, "{status} {text} {body}");
    assert_eq!(body["labels"]["from"], "lucina");
    assert_eq!(body["labels"]["act"], "true");
    assert_eq!(body["labels"]["lucina.system"], "true");
    assert!(body["id"].as_str().is_some_and(|s| !s.is_empty()), "{body}");
}

#[test]
fn service_lucina_is_not_an_unknown_caller() {
    let d = Daemon::start();
    let (status, body, text) = http(&d.socket(), "GET", "/agents", Some("service:lucina"), None);
    assert_eq!(status, 200, "{status} {text} {body}");
    assert!(body["agents"].is_array(), "{body}");
}
