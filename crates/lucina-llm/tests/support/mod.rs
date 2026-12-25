//! Test helper: count what a model logs, so "logged once" is a test and not a hope.
//!
//! Kept hand-written on purpose — pulling `tracing-subscriber` in would touch `Cargo.lock`,
//! which this change may not. Only event targets are recorded, which is all these tests ask.

use std::sync::{Arc, Mutex};

use tracing::{Event, Subscriber};

#[derive(Default)]
struct Recorder {
    targets: Mutex<Vec<&'static str>>,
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
