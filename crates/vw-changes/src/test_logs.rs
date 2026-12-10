//! Test-only capture of the `tracing` events a piece of code emits on the current thread.

#![allow(clippy::unwrap_used)]

use std::cell::RefCell;
use std::fmt::Write as _;
use std::sync::Once;

use tracing::field::{Field, Visit};
use tracing::{Event, Metadata, Subscriber, span};

/// One event as text: the message, then ` name=value` for every other field.
struct Text(String);

impl Visit for Text {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            write!(self.0, "{value:?}").unwrap();
        } else {
            write!(self.0, " {}={value:?}", field.name()).unwrap();
        }
    }
}

thread_local! {
    /// The events of the capture running on this thread, if any.
    static SINK: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// One process-wide subscriber that enables every event and hands it to the capture of the thread that
/// emitted it. Installed once: a scoped subscriber per test would race with the callsite interest that other
/// test threads cache while they run without one.
struct Capture;

impl Subscriber for Capture {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut text = Text(String::new());
        event.record(&mut text);
        SINK.with(|sink| {
            if let Some(events) = sink.borrow_mut().as_mut() {
                events.push(text.0);
            }
        });
    }

    fn enter(&self, _: &span::Id) {}

    fn exit(&self, _: &span::Id) {}
}

/// Runs `run` and returns its result with every event it logged on this thread, one text line each.
pub(crate) fn capture<R>(run: impl FnOnce() -> R) -> (R, Vec<String>) {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        tracing::subscriber::set_global_default(Capture).unwrap();
    });
    SINK.with(|sink| *sink.borrow_mut() = Some(Vec::new()));
    let result = run();
    let events = SINK
        .with(|sink| sink.borrow_mut().take())
        .unwrap_or_default();
    (result, events)
}
