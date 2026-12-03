//! One admission pass over a reply's invalidators (`PendingCall::finish`): when several fired, the reason the
//! agent reads keeps the fixed order — profile binding, profile switch, browser switch, the person's Stop — and a
//! Stop of the whole chat or turn reads "work ended". Guards the order of `finish` checks.
use super::{agent_browser::Browser, owner, person_stop, test_support};
use serde_json::json;

async fn chat() -> crate::Core {
    let core = crate::offline_core::start_with("admission-order", |config, root| {
        config.chrome_control.package = Some(root.join("package"));
    })
    .await;
    let _ = core
        .shared
        .store
        .load(
            json!({"session":{"id":"s"},"history":[],"turns":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let _calls = test_support::answering(&core.shared, |_, _| json!({"applied":true}));
    core
}

fn person_stop(core: &crate::Core) {
    let _ = core
        .shared
        .chrome_control
        .person_stopped(&[person_stop::Stopped {
            chat: "s".into(),
            browser: Browser::Chrome,
            turn: None,
            cause: person_stop::Cause::Person,
        }]);
}

fn capture(core: &crate::Core) -> person_stop::PendingCall {
    person_stop::PendingCall::new(
        &core.shared,
        "s",
        "chrome_execute",
        &json!({"sessionId":"t","action":"page.read"}),
    )
}

fn reply() -> owner::Answer {
    owner::Answer::Helper(json!({"structuredContent":{"status":"completed"}}))
}

#[tokio::test]
async fn the_browser_switch_reason_precedes_the_persons_stop() {
    let core = chat().await;
    let pending = capture(&core);
    person_stop(&core);
    core.browser_enabled(Browser::Chrome, false).await.unwrap();
    let reason = pending
        .finish(&core.shared, "s", Browser::Chrome, &reply())
        .unwrap_err();
    assert!(reason.contains("stopped by its switch"), "{reason}");
    // The action was sent: the reason starts with the unknown-outcome start, never a bare sentence that the adapter
    // would label "Not run".
    assert!(reason.starts_with("Outcome unknown:"), "{reason}");
    core.shutdown().await;
}

#[tokio::test]
async fn the_persons_stop_alone_gives_its_own_reason() {
    let core = chat().await;
    let pending = capture(&core);
    person_stop(&core);
    let reason = pending
        .finish(&core.shared, "s", Browser::Chrome, &reply())
        .unwrap_err();
    assert_eq!(
        reason,
        person_stop::stop_unconfirmed(Browser::Chrome, false)
    );
    // Before anything was sent the same Stop says "Not run".
    assert_eq!(
        pending
            .check_before_send(&core.shared, "s", Browser::Chrome, &reply())
            .unwrap_err(),
        person_stop::refusal(Browser::Chrome)
    );
    core.shutdown().await;
}

#[tokio::test]
async fn a_chat_stop_without_a_reason_reads_work_ended() {
    let core = chat().await;
    let pending = capture(&core);
    crate::stops::stopped(&core.shared, "s");
    let reason = pending
        .finish(&core.shared, "s", Browser::Chrome, &reply())
        .unwrap_err();
    assert_eq!(reason, person_stop::ended_unconfirmed(Browser::Chrome));
    assert_eq!(
        pending
            .check_before_send(&core.shared, "s", Browser::Chrome, &reply())
            .unwrap_err(),
        person_stop::ended(Browser::Chrome)
    );
    core.shutdown().await;
}

#[tokio::test]
async fn nothing_changed_admits_the_reply() {
    let core = chat().await;
    let pending = capture(&core);
    pending
        .finish(&core.shared, "s", Browser::Chrome, &reply())
        .unwrap();
    core.shutdown().await;
}

fn ended_connection(core: &crate::Core) {
    let _ = core
        .shared
        .chrome_control
        .person_stopped(&[person_stop::Stopped {
            chat: "s".into(),
            browser: Browser::Chrome,
            turn: None,
            cause: person_stop::Cause::ConnectionEnded,
        }]);
}

/// The helper's answer came back after the action was sent: when the person pressed Stop meanwhile the reply says
/// the outcome is unknown and must be checked, never "Not run" (even a completed answer is replaced).
#[tokio::test]
async fn a_stop_after_the_action_was_sent_says_the_outcome_is_unknown() {
    let core = chat().await;
    let pending = capture(&core);
    person_stop(&core);
    let reason = pending
        .finish(&core.shared, "s", Browser::Chrome, &reply())
        .unwrap_err();
    assert!(reason.starts_with("Outcome unknown:"), "{reason}");
    assert!(!reason.contains("Not run"), "{reason}");
    assert!(reason.contains("pressed Stop"), "{reason}");
    core.shutdown().await;
}

/// A turn that ended while an action that was already sent waited for its answer: also unknown.
#[tokio::test]
async fn a_turn_that_ended_after_the_action_was_sent_says_the_outcome_is_unknown() {
    let core = chat().await;
    let pending = capture(&core);
    crate::stops::stopped(&core.shared, "s");
    let reason = pending
        .finish(&core.shared, "s", Browser::Chrome, &reply())
        .unwrap_err();
    assert!(reason.starts_with("Outcome unknown:"), "{reason}");
    assert!(!reason.contains("Not run"), "{reason}");
    core.shutdown().await;
}

/// A lost connection, a closed window or an expired lease is typed state of its own: nobody pressed Stop, so no
/// reply says so, before or after the action was sent.
#[tokio::test]
async fn a_connection_that_ended_never_says_the_user_pressed_stop() {
    let core = chat().await;
    let pending = capture(&core);
    ended_connection(&core);
    let before = super::reconnect::stopped(&core.shared, "s", Browser::Chrome).unwrap_err();
    assert!(before.starts_with("Not run:"), "{before}");
    assert!(before.contains("connection"), "{before}");
    assert!(!before.contains("pressed Stop"), "{before}");
    let after = pending
        .finish(&core.shared, "s", Browser::Chrome, &reply())
        .unwrap_err();
    assert!(after.starts_with("Outcome unknown:"), "{after}");
    assert!(after.contains("connection ended"), "{after}");
    assert!(!after.contains("pressed Stop"), "{after}");
    core.shutdown().await;
}

/// The helper's own refusal for a suspended session ran nothing: after the person's Stop that is still "Not run".
#[tokio::test]
async fn a_suspended_session_answer_after_a_stop_is_still_not_run() {
    let core = chat().await;
    let pending = capture(&core);
    person_stop(&core);
    let suspended =
        owner::Answer::Helper(json!({"structuredContent":{"error":{"code":"CONTROL_SUSPENDED"}}}));
    let reason = pending
        .finish(&core.shared, "s", Browser::Chrome, &suspended)
        .unwrap_err();
    assert_eq!(reason, person_stop::refusal(Browser::Chrome));
    core.shutdown().await;
}
