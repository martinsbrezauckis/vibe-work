//! Removal waits for the owning chat's closing holder, while retaining Vibe's refusal for a second holder.
//! Depends on the side-effect-free worktree probe helper; called by cargo test.

use super::{held_copy_reason, probe_until_unheld};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[tokio::test]
async fn a_closing_own_holder_is_rechecked_before_refusal() {
    let calls = AtomicUsize::new(0);
    let result = probe_until_unheld(
        || {
            let call = calls.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok(if call == 0 {
                    ("kept_in_use".to_owned(), 1)
                } else {
                    ("removed".to_owned(), 0)
                })
            }
        },
        Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert_eq!(result, ("removed".to_owned(), 0));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_second_holder_remains_a_hard_refusal() {
    let calls = AtomicUsize::new(0);
    let result = probe_until_unheld(
        || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(("kept_in_use".to_owned(), 2)) }
        },
        Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert_eq!(result, ("kept_in_use".to_owned(), 2));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn one_unreleased_holder_is_not_claimed_as_another_chat() {
    assert_eq!(
        held_copy_reason(1),
        "A chat still uses this copy; it was not removed."
    );
}
