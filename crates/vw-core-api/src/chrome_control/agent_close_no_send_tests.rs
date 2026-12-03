//! A Stop at the no-op close boundary must not say an unissued close may have run.
use super::*;
use crate::chrome_control::agent_firefox_close_tests::fixture;
use vw_platform::sync::LockRecover;

#[tokio::test]
async fn stop_after_no_close_was_sent_keeps_the_pre_send_reason() {
    let mut failures = Vec::new();
    for firefox in [true, false] {
        let (core, calls) = fixture(if firefox {
            "close-no-send-firefox"
        } else {
            "close-no-send-chrome"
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
        let browser = if firefox {
            Browser::Firefox
        } else {
            Browser::Chrome
        };
        let profile = if firefox {
            "firefox:agent"
        } else {
            "chrome:work"
        };
        let chrome = &core.shared.chrome_control;
        if firefox {
            *chrome.owner.firefox_pairing.lock_or_recover() = (PairingState::WindowClosed, None);
        } else {
            profile_bindings::remember(chrome, "s", profile, Some("ended")).unwrap();
            chrome
                .work
                .lock_or_recover()
                .open("ended", "s", "stopped", profile, None);
        }
        let args = json!({"action":"close_browser", "profileId":profile});
        let pending =
            super::super::person_stop::PendingCall::new(&core.shared, "s", "chrome_session", &args);
        crate::stops::stopped(&core.shared, "s");
        let _ = chrome.person_stopped(&[super::super::person_stop::Stopped {
            chat: "s".into(),
            browser,
            turn: None,
            cause: super::super::person_stop::Cause::Person,
        }]);
        let before = calls.lock_or_recover().len();
        let result = if firefox {
            close_firefox(&core.shared, "s", profile, &pending).await
        } else {
            close_person_browser(&core.shared, "s", profile, browser, &pending, None).await
        };
        let reason = result.unwrap_err();
        let expected = super::super::person_stop::refusal(browser);
        if reason != expected {
            failures.push(format!("{profile}: {reason:?} != {expected:?}"));
        }
        let sent = calls.lock_or_recover()[before..]
            .iter()
            .any(|(tool, args)| {
                (tool == "chrome_status" && args["_firefoxWindow"] == "close")
                    || (tool == "chrome_session" && args["action"] == "delete")
                    || (tool == "chrome_execute" && args["action"] == "windows.remove")
            });
        if sent {
            failures.push(format!("{profile}: a close/delete was unexpectedly sent"));
        }
        core.shutdown().await;
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));
}
