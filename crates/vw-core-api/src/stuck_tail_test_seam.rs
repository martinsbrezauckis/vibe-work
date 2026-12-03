//! Holds a completed resume before `RetryReopen` finishes its success tail.
//!
//! There is one process-wide pause slot, and tests run in parallel: a test that arms it takes `serial()` first, so
//! only one such test runs at a time and none finds the slot taken or loses its pause to another test.

use std::sync::Mutex;

use tokio::sync::oneshot;
use vw_platform::sync::LockRecover;

struct Pause {
    core: usize,
    id: String,
    phase: Phase,
    fail_after_reply: bool,
    reached: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    NativeReply,
    Completed,
}

static PAUSE: Mutex<Option<Pause>> = Mutex::new(None);
#[cfg(unix)]
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Held for a whole completion-tail test. Dropping it also empties the slot, so a test that fails before it
/// releases its pause cannot leave one armed for the next test.
#[cfg(unix)]
pub(crate) struct Serial {
    _turn: tokio::sync::MutexGuard<'static, ()>,
}

#[cfg(unix)]
pub(crate) async fn serial() -> Serial {
    Serial {
        _turn: ONE_AT_A_TIME.lock().await,
    }
}

#[cfg(unix)]
impl Drop for Serial {
    fn drop(&mut self) {
        PAUSE.lock_or_recover().take();
    }
}

#[cfg(unix)]
fn arm(
    _serial: &Serial,
    core: usize,
    id: &str,
    phase: Phase,
    fail_after_reply: bool,
) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (reached_tx, reached_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let old = PAUSE.lock_or_recover().replace(Pause {
        core,
        id: id.to_owned(),
        phase,
        fail_after_reply,
        reached: reached_tx,
        release: release_rx,
    });
    assert!(old.is_none(), "only one completion-tail test may be armed");
    (reached_rx, release_tx)
}

#[cfg(unix)]
pub(crate) fn arm_native(
    serial: &Serial,
    core: usize,
    id: &str,
) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    arm(serial, core, id, Phase::NativeReply, false)
}

#[cfg(unix)]
pub(crate) fn arm_native_failure(
    serial: &Serial,
    core: usize,
    id: &str,
) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    arm(serial, core, id, Phase::NativeReply, true)
}

#[cfg(unix)]
pub(crate) fn arm_completed(
    serial: &Serial,
    core: usize,
    id: &str,
) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    arm(serial, core, id, Phase::Completed, false)
}

pub(crate) async fn pause_native(core: usize, id: &str) -> bool {
    pause(core, id, Phase::NativeReply).await
}

pub(crate) async fn pause_completed(core: usize, id: &str) {
    let _ = pause(core, id, Phase::Completed).await;
}

async fn pause(core: usize, id: &str, phase: Phase) -> bool {
    let waiting = {
        let mut armed = PAUSE.lock_or_recover();
        if armed
            .as_ref()
            .is_some_and(|pause| pause.core == core && pause.id == id && pause.phase == phase)
        {
            armed.take()
        } else {
            None
        }
    };
    if let Some(waiting) = waiting {
        let _ = waiting.reached.send(());
        let _ = waiting.release.await;
        waiting.fail_after_reply
    } else {
        false
    }
}
