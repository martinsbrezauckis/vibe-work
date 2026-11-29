//! Test barrier for a refresh worker's second admission behind a queued restart writer.
//! Called by plugin refresh only in tests; keys keep concurrent fixtures separate.
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use tokio::sync::oneshot;
use vw_platform::sync::LockRecover;

use crate::core::Shared;

pub(crate) struct Hook {
    pub entered: oneshot::Sender<()>,
    pub resume: oneshot::Receiver<()>,
}

static HOOKS: OnceLock<Mutex<HashMap<usize, Hook>>> = OnceLock::new();
static UNCERTAIN_AFTER_RESUME: Mutex<Option<String>> = Mutex::new(None);

#[cfg(unix)]
pub(crate) fn arm_uncertain_after_resume(id: &str) {
    *UNCERTAIN_AFTER_RESUME.lock_or_recover() = Some(id.to_owned());
}

pub(super) fn take_uncertain_after_resume(id: &str) -> bool {
    let mut armed = UNCERTAIN_AFTER_RESUME.lock_or_recover();
    if armed.as_deref() == Some(id) {
        armed.take();
        true
    } else {
        false
    }
}

fn hooks() -> &'static Mutex<HashMap<usize, Hook>> {
    HOOKS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn install(shared: &Shared, hook: Hook) {
    hooks()
        .lock_or_recover()
        .insert(std::ptr::from_ref(shared) as usize, hook);
}

pub(super) async fn before_switch(shared: &Shared) {
    let hook = hooks()
        .lock_or_recover()
        .remove(&(std::ptr::from_ref(shared) as usize));
    if let Some(hook) = hook {
        let _ = hook.entered.send(());
        let _ = hook.resume.await;
        // Matches the continuation's nested admission at the old ordering boundary.
        let _admission = shared.supervisor.admission().await;
    }
}
