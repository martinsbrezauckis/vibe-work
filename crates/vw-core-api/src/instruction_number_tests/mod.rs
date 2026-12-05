//! The saved-instruction number rule at the dispatcher: every send compares the chat's number with the saves.
//! Uses the deterministic multiplexed Vibe stand-in (`instruction_number_rig.rs`); each test waits on an event of
//! that server (a held answer), never on a timer.

#[path = "../instruction_number_rig.rs"]
mod rig;

mod ordinary;
mod project;
mod project_hooks;
mod races;
mod refusals;
mod routes;
mod run_now;
mod work;

use rig::Rig;
use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Wake, Waker};
use vw_gate::Reply;

use crate::CoreError;

// The sentences come from the shared vocabulary; the window's own tests hold the exact wording and check it against
// the same source.
pub(super) const S1: &str = vw_vocabulary::texts::SAVED_INSTRUCTIONS_WORKING;
pub(super) const S2: &str = vw_vocabulary::texts::SAVED_INSTRUCTIONS_PROCESS;
pub(super) const S3: &str = vw_vocabulary::texts::SAVED_INSTRUCTIONS_QUEUE;
pub(super) const S4: &str = vw_vocabulary::texts::SAVED_INSTRUCTIONS_SAVED_DURING_SEND;
pub(super) const S5: &str = vw_vocabulary::texts::SAVED_INSTRUCTIONS_OTHER;

fn position(methods: &[String], name: &str) -> usize {
    methods
        .iter()
        .position(|method| method == name)
        .unwrap_or_else(|| panic!("{name} was not sent: {methods:?}"))
}

/// Both requests were sent, and the first request of `first` preceded the first request of `second`.
pub(super) fn sent_before(methods: &[String], first: &str, second: &str) {
    assert!(
        position(methods, first) < position(methods, second),
        "{first} must come before {second}: {methods:?}"
    );
}

pub(super) fn never_sent(methods: &[String], name: &str) {
    assert!(
        !methods.iter().any(|method| method == name),
        "{name} must not be sent: {methods:?}"
    );
}

/// A refusal that says why the saved instructions are not in the chat yet.
pub(super) fn refused(result: Result<Reply, CoreError>, sentence: &str) {
    let error = result
        .err()
        .unwrap_or_else(|| panic!("the send must be refused"));
    assert_eq!(error.message, sentence);
    assert_eq!(error.server_code.as_deref(), Some("instructionsNotApplied"));
}

/// Waits until `enough` holds, polling the call log; a barrier on a background step that has no answer to wait on.
pub(super) async fn until(what: &str, mut enough: impl FnMut() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while !enough() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("did not happen: {what}"));
}

struct Woken(tokio::sync::Notify);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.notify_one();
    }
}

/// Polls the save once to start its file mutation, then drops it without entering Apply.
pub(super) async fn cancelled_after<T>(
    future: impl Future<Output = T>,
    after_first_poll: impl FnOnce(),
    changed: impl Fn() -> bool,
) {
    let mut future = std::pin::pin!(future);
    let woken = Arc::new(Woken(tokio::sync::Notify::new()));
    let waker = Waker::from(Arc::clone(&woken));
    assert!(
        future
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending(),
        "the save finished before it was cancelled"
    );
    after_first_poll();
    // Pending may already be Apply waiting for the held lock, in which case
    // there is no further save wake to wait for.
    if !changed() {
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(20), woken.0.notified())
                .await
                .is_ok(),
            "the file mutation did not wake the save"
        );
        assert!(changed(), "the save woke before the file mutation finished");
    }
}

#[tokio::test]
async fn cancellation_observes_a_change_before_waiting_for_a_wake() {
    let refresh = tokio::sync::Mutex::new(());
    let held = refresh.lock().await;
    let changed = std::cell::Cell::new(false);
    let save = async {
        // The blocking result is already available in this poll. The held lock is
        // the first Pending, and cannot wake the fixture while the guard is held.
        changed.set(true);
        let _refresh = refresh.lock().await;
    };
    let mut cancelled = std::pin::pin!(cancelled_after(save, || {}, || changed.get()));
    let mut context = Context::from_waker(Waker::noop());
    assert!(
        cancelled.as_mut().poll(&mut context).is_ready(),
        "the file changed before the first Pending; cancellation must not wait for Apply"
    );
    drop(held);
}
