//! The loopback model-list gateway a test owns: bound on port 0, it answers every request with
//! one canned reply, or answers nothing at all. `Drop` closes it, so a test that panics leaves
//! no listener and no thread behind. Used by `tests/lucinacode_acp.rs` (the start script) and
//! `tests/acp_models.rs` (the provider).

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct Gateway {
    /// What an agent or a script asks: an OpenAI-style list on this machine.
    pub url: String,
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// Held by `silent`: the port stays open and nobody reads it.
    listener: Option<TcpListener>,
}

impl Gateway {
    fn bind() -> (TcpListener, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let addr = listener.local_addr().unwrap();
        (listener, addr)
    }

    fn at(addr: SocketAddr, stop: Arc<AtomicBool>) -> Gateway {
        Gateway {
            url: format!("http://127.0.0.1:{}/v1/models", addr.port()),
            addr,
            stop,
            worker: None,
            listener: None,
        }
    }

    /// Sends exactly these bytes as the answer to every request.
    pub fn answering(raw: impl Into<String>) -> Gateway {
        let raw = raw.into();
        let (listener, addr) = Gateway::bind();
        let stop = Arc::new(AtomicBool::new(false));
        let watching = stop.clone();
        let worker = std::thread::spawn(move || {
            for conn in listener.incoming() {
                if watching.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(mut conn) = conn else { break };
                // The request itself is not read further than its first packet.
                let mut buf = [0u8; 512];
                let _ = conn.read(&mut buf);
                let _ = conn.write_all(raw.as_bytes());
                let _ = conn.flush();
            }
        });
        let mut gateway = Gateway::at(addr, stop);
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
        let (listener, addr) = Gateway::bind();
        let mut gateway = Gateway::at(addr, Arc::new(AtomicBool::new(false)));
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
