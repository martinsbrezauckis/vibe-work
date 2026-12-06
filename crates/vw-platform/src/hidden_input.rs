//! The person's switch for hidden-window browser input (Settings > Browser, default off). Kept apart from the native
//! input adapters, which only some builds compile. Set by the core at start and on every change; read by each OS
//! adapter before it decides whether a window that is not shown may still receive an input.
use std::sync::atomic::{AtomicBool, Ordering};

static ALLOWED: AtomicBool = AtomicBool::new(false);

/// Records whether the person allowed the agent to use the browser while Vibe Work is hidden.
pub fn set(allowed: bool) {
    ALLOWED.store(allowed, Ordering::Release);
}

/// Whether the person allowed it.
#[must_use]
pub fn allowed() -> bool {
    ALLOWED.load(Ordering::Acquire)
}
