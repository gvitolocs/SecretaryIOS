//! Test helper: count what a model logs, so "logged once" is a test and not a hope, and read what a
//! line says, so "the provider's words stay out of the log" is a test too.
//!
//! Kept hand-written on purpose — pulling `tracing-subscriber` in would touch `Cargo.lock`,
//! which this change may not.

use std::cell::RefCell;
use std::sync::{Arc, Mutex, OnceLock};

use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};

#[derive(Default)]
struct Found {
    targets: Vec<&'static str>,
    lines: Vec<String>,
}

/// One event rendered to `message field=value …`, which is what a log line the owner reads is.
#[derive(Default)]
struct Line(Option<String>, String);

impl Visit for Line {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.push(field, value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.push(field, format!("{value:?}"));
    }
}

impl Line {
    fn push(&mut self, field: &Field, value: String) {
        if field.name() == "message" {
            self.0 = Some(value);
        } else {
            if !self.1.is_empty() {
                self.1.push(' ');
            }
            self.1.push_str(&format!("{}={value}", field.name()));
        }
    }

    fn finish(self) -> String {
        match self.0 {
            Some(message) if self.1.is_empty() => message,
            Some(message) => format!("{message} {}", self.1),
            None => self.1,
        }
    }
}

#[derive(Default)]
struct Recorder(Mutex<Found>);

impl Recorder {
    fn take(&self) -> Found {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

// The captures open on this thread, innermost last: the recorder an event emitted here lands in.
thread_local! {
    static CAPTURES: RefCell<Vec<Arc<Recorder>>> = const { RefCell::new(Vec::new()) };
}

/// The subscriber of the whole test binary: every event goes to the capture open on the thread that
/// emitted it, and to none when that thread has none.
///
/// A thread-local default (`set_default`) cannot do this job: a callsite's interest is cached for the
/// whole process by whichever subscriber happened to be current when that callsite first ran, so which
/// lines a capture sees would depend on which other tests ran first and on which thread — a callsite
/// cached as disabled is skipped before this thread's capture is ever asked. Being asked at every
/// event, as here, is what makes a log-line test the same test on every run.
struct Hub;

impl Subscriber for Hub {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn register_callsite(&self, _: &tracing::Metadata<'_>) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::Id {
        tracing::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::Id, _: &tracing::Id) {}

    fn event(&self, event: &Event<'_>) {
        CAPTURES.with(|cs| {
            let Some(rec) = cs.borrow().last().cloned() else {
                return;
            };
            let mut line = Line::default();
            event.record(&mut line);
            let target = event.metadata().target();
            rec.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .targets
                .push(target);
            rec.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .lines
                .push(line.finish());
        });
    }

    fn enter(&self, _: &tracing::Id) {}

    fn exit(&self, _: &tracing::Id) {}
}

/// The end of a capture: after the guard is dropped, this thread's events are nobody's again.
struct Capture;

impl Drop for Capture {
    fn drop(&mut self) {
        CAPTURES.with(|cs| {
            cs.borrow_mut().pop();
        });
    }
}

/// Opens a capture on this thread for as long as the guard lives, runs `f`, then hands back what was
/// logged. The capture belongs to this thread, so use it only in a single-threaded `#[tokio::test]`.
async fn captured<F: std::future::Future>(f: F) -> (F::Output, Found) {
    static HUB: OnceLock<()> = OnceLock::new();
    HUB.get_or_init(|| {
        tracing::subscriber::set_global_default(Hub)
            .expect("a subscriber that is not the tests' capture is installed already")
    });
    let rec = Arc::new(Recorder::default());
    CAPTURES.with(|cs| cs.borrow_mut().push(rec.clone()));
    let out = {
        let _guard = Capture;
        f.await
    };
    (out, rec.take())
}

/// Runs `f` with a recording subscriber installed and returns its output with how many events
/// carried `target`.
#[allow(dead_code)]
pub async fn with_target_count<F: std::future::Future>(
    target: &'static str,
    f: F,
) -> (F::Output, usize) {
    let (out, found) = captured(f).await;
    (out, found.targets.iter().filter(|t| *t == &target).count())
}

/// Runs `f` with a recording subscriber installed and returns its output with every line it logged,
/// rendered as the owner would read it.
#[allow(dead_code)]
pub async fn with_log_lines<F: std::future::Future>(f: F) -> (F::Output, Vec<String>) {
    let (out, found) = captured(f).await;
    (out, found.lines)
}

/// The agents daemon's own helper for writing a fake command-line tool, included by path rather than
/// copied — the same way `lucina-agentd`'s integration tests reach it
/// (`crates/lucina-agentd/tests/devices.rs:40`).
///
/// This is the method the lead's round-4 decision asks for everywhere a test writes one. A `write` plus a
/// `chmod` leaves a window in which the name exists but is not yet executable, and a test that spawns in it
/// sees `ETXTBSY` (`/bin/sh: bad interpreter: Text file busy`): `TC-C038-FIX3-BRIEF.md` measured one red run
/// of `the_tier_lands_on_the_turn_and_not_on_the_chain` in eight on the host, and the helper exists because
/// that race was measured rather than imagined — 110 busy results in 1500 rounds for `fs::write` +
/// `set_permissions`, 0 for this. Every fake tool in these tests comes through it now.
#[allow(dead_code)]
#[path = "../../../lucina-agentd/src/testutil.rs"]
mod agentd;

/// The helper, for every suite that compiles this module in. A suite that writes no fake tool has no use
/// for it, which is a fact about that binary and not a reason to leave the others without the re-export.
#[allow(dead_code, unused_imports)]
pub use agentd::write_exec;
