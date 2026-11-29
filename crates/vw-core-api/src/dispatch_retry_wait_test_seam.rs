//! Deterministically restarts the server between a retry's two dispatch waits.

use std::sync::Mutex;
use vw_platform::sync::LockRecover;

static FAIL_ONCE: Mutex<Option<String>> = Mutex::new(None);

#[cfg(unix)]
pub(crate) fn arm(session_id: &str) {
    *FAIL_ONCE.lock_or_recover() = Some(session_id.to_owned());
}

pub(crate) fn take(session_id: &str) -> bool {
    let mut armed = FAIL_ONCE.lock_or_recover();
    if armed.as_deref() == Some(session_id) {
        armed.take();
        true
    } else {
        false
    }
}
