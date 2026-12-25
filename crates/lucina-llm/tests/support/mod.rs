//! Test helper: count what a model logs, so "logged once" is a test and not a hope, and read what a
//! line says, so "the provider's words stay out of the log" is a test too.
//!
//! Kept hand-written on purpose — pulling `tracing-subscriber` in would touch `Cargo.lock`,
//! which this change may not.

use std::sync::{Arc, Mutex};

use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};

#[derive(Default)]
struct Recorder {
    targets: Mutex<Vec<&'static str>>,
    lines: Mutex<Vec<String>>,
}

impl Recorder {
    fn count(&self, target: &str) -> usize {
        self.targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|t| *t == &target)
            .count()
    }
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

impl Subscriber for Recorder {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::Id {
        tracing::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::Id, _: &tracing::Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut line = Line::default();
        event.record(&mut line);
        self.lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(line.finish());
        self.targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(event.metadata().target());
    }

    fn enter(&self, _: &tracing::Id) {}

    fn exit(&self, _: &tracing::Id) {}
}

/// Runs `f` with a recording subscriber installed and returns its output with how many events
/// carried `target`. The guard restores the previous subscriber when `f` finishes or panics, and
/// it lives on the test thread, so use it only in a single-threaded `#[tokio::test]`.
pub async fn with_target_count<F: std::future::Future>(
    target: &'static str,
    f: F,
) -> (F::Output, usize) {
    let rec = Arc::new(Recorder::default());
    let out = {
        let _guard = tracing::subscriber::set_default(rec.clone());
        f.await
    };
    (out, rec.count(target))
}

/// Runs `f` with a recording subscriber installed and returns its output with every line it logged,
/// rendered as the owner would read it.
pub async fn with_log_lines<F: std::future::Future>(f: F) -> (F::Output, Vec<String>) {
    let rec = Arc::new(Recorder::default());
    let out = {
        let _guard = tracing::subscriber::set_default(rec.clone());
        f.await
    };
    let lines = rec
        .lines
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    (out, lines)
}
