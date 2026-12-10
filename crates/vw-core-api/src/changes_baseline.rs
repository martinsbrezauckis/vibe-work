//! Limits and progress reporting for a Changes baseline recorded before a session works.
//! Depends on the Changes recorder and optional test hooks.

use std::sync::Arc;
use std::time::Duration;

/// Default of `CoreConfig::changes_baseline_limit`: longest a baseline may take before the session's first
/// turn is sent without one.
pub(crate) const BASELINE_LIMIT: Duration = Duration::from_secs(15);

/// Files a recording may list before its limit grows: up to this many the limit is exactly [`BASELINE_LIMIT`] (a folder
/// of this size is read well inside it, also on a Windows host with real-time scanning).
pub(crate) const BASELINE_FREE_FILES: usize = 2_000;

/// Extra time allowed for every listed file past [`BASELINE_FREE_FILES`]. MEASURED (2026-12-07, Windows 11 guest with
/// real-time scanning on, 12 cores): the first recording in a new process of 30,180 real project files (815 MB) took
/// 208.9 s twice (two separate fresh copies), later ones 32.5 s; 30,000 small files took 11.3 s. (208.9 - 15) s over
/// (30,180 - 2,000) files is 6.9 ms; 8 ms adds about 15 %, so such a folder is allowed 240 s.
pub(crate) const BASELINE_PER_FILE: Duration = Duration::from_millis(8);

/// The longest a recording's limit may grow to: 5 minutes (a folder of about 37,000 real files at the measured cold rate).
pub(crate) const BASELINE_CEILING: Duration = Duration::from_secs(300);

/// The limit for a recording that listed `files` files: `base` up to `free` files, then `per_file` more for every
/// file past that, never above `ceiling` (and never below `base`).
pub(crate) fn scaled_limit(
    base: Duration,
    files: usize,
    free: usize,
    per_file: Duration,
    ceiling: Duration,
) -> Duration {
    let extra = u32::try_from(files.saturating_sub(free))
        .map_or(Duration::MAX, |n| per_file.saturating_mul(n));
    base.saturating_add(extra).min(ceiling.max(base))
}

/// What a recording tells the deadline: how many files it listed, and (tests) that it did.
pub(crate) struct Listed {
    pub(crate) files: std::sync::atomic::AtomicUsize,
    hooks: Option<Arc<dyn crate::changes_slots::ChangesTestHooks>>,
    session: String,
}

impl Listed {
    pub(crate) fn new(
        session: &str,
        hooks: Option<Arc<dyn crate::changes_slots::ChangesTestHooks>>,
    ) -> Self {
        Self {
            files: std::sync::atomic::AtomicUsize::new(0),
            hooks,
            session: session.to_owned(),
        }
    }
}

impl vw_changes::RecordProgress for Listed {
    fn listed(&self, files: usize) {
        self.files
            .fetch_max(files, std::sync::atomic::Ordering::SeqCst);
        if let Some(hooks) = &self.hooks {
            hooks.after_listing(&self.session);
        }
    }
}
