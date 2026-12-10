//! Lets the caller of a recording that runs on its own thread learn how many files it has to read.
//!
//! A recording reads and hashes every file of the folder, so its duration grows with the file count; a caller that
//! bounds the time (the core, before a chat's first piece of work) can allow more for a bigger folder, but only knows
//! the count once the folder has been listed. The recording announces it to the sink the caller set for its thread, and
//! does nothing when none is set. Depends on nothing. Called by: `worktree::scan` (announces), the core (sets the sink).
//! Invariants: the announcement is made once per scan, before any file is hashed; a sink never changes what a scan
//! does or returns.

use std::cell::RefCell;
use std::sync::Arc;

/// Receives the number of files a scan listed.
pub trait RecordProgress: Send + Sync {
    /// The scan on this thread listed `files` files (every file it may have to read and hash).
    fn listed(&self, files: usize);
}

thread_local! {
    static SINK: RefCell<Option<Arc<dyn RecordProgress>>> = const { RefCell::new(None) };
}

/// Runs `work` with `sink` receiving the announcements of the scans `work` makes on this thread.
pub fn with_record_progress<R>(sink: Arc<dyn RecordProgress>, work: impl FnOnce() -> R) -> R {
    struct Restore(Option<Arc<dyn RecordProgress>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SINK.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(SINK.with(|slot| slot.borrow_mut().replace(sink)));
    work()
}

/// Announces `files` to the sink of this thread, if any.
pub(crate) fn listed(files: usize) {
    let sink = SINK.with(|slot| slot.borrow().clone());
    if let Some(sink) = sink {
        sink.listed(files);
    }
}

#[cfg(test)]
#[path = "record_progress_tests.rs"]
mod tests;
