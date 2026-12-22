//! The loopback model-list gateway a test owns: bound on port 0, it answers every request with
//! one canned reply, or answers nothing at all. It writes down the first line of every request it
//! is served, which is how a test sees whether an ask came to it or to some proxy instead. `Drop`
//! closes it, so a test that panics leaves no listener and no thread behind. Used by
//! `tests/lucinacode_acp.rs` (the start script) and `tests/acp_models.rs` (the provider).

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub struct Gateway {
    /// What an agent or a script asks: an OpenAI-style list on this machine.
    pub url: String,
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    /// The first line of each request this listener was served.
    seen: Arc<Mutex<Vec<String>>>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// Held by `silent`: the port stays open and nobody reads it.
    listener: Option<TcpListener>,
}

impl Gateway {
    fn at(addr: SocketAddr, stop: Arc<AtomicBool>, seen: Arc<Mutex<Vec<String>>>) -> Gateway {
        Gateway {
            url: format!("http://127.0.0.1:{}/v1/models", addr.port()),
            addr,
            stop,
            seen,
            worker: None,
            listener: None,
        }
    }

    /// The requests this listener was served, oldest first. A proxy is asked the same URL in
    /// absolute form (`GET http://127.0.0.1:PORT/v1/models`); the gateway itself, in origin form
    /// (`GET /v1/models`). So a test can tell who the ask really went to.
    pub fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Sends exactly these bytes as the answer to every request.
    pub fn answering(raw: impl Into<String>) -> Gateway {
        let raw = raw.into();
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let watching = stop.clone();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let serving = seen.clone();
        let worker = std::thread::spawn(move || {
            for conn in listener.incoming() {
                if watching.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(mut conn) = conn else { break };
                // The request itself is not read further than its first packet.
                let mut buf = [0u8; 512];
                if let Ok(n) = conn.read(&mut buf) {
                    let head = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    serving.lock().unwrap_or_else(|p| p.into_inner()).push(head);
                }
                let _ = conn.write_all(raw.as_bytes());
                let _ = conn.flush();
            }
        });
        let mut gateway = Gateway::at(addr, stop, seen);
        gateway.worker = Some(worker);
        gateway
    }

    /// HTTP 200 with this JSON body.
    pub fn serving(body: &str) -> Gateway {
        Gateway::answering(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        ))
    }

    /// A port that never answers: a request goes on until its own time limit.
    pub fn silent() -> Gateway {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let addr = listener.local_addr().unwrap();
        let mut gateway = Gateway::at(
            addr,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(Vec::new())),
        );
        gateway.listener = Some(listener);
        gateway
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // The answer loop sits in `accept` until a connection wakes it.
        if let Ok(mut conn) = TcpStream::connect(self.addr) {
            let _ = conn.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n");
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
