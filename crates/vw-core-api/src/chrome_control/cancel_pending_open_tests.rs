//! A chat's own live session that waits for the browser to confirm the cancel of a timed-out read is not an
//! unconfirmed start: an open in that window must not fence the chat's later opens.
use crate::chrome_control::{
    owner,
    profile_binding_tests::{connected, open},
    profile_bindings as bindings, test_support,
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// The helper's row for the chat's confirmed session while its cancel is outstanding.
fn waiting_row(profile: &str) -> Value {
    json!({
        "sessionId":"live", "clientId":"vibework-owner", "clientSessionId":"s", "profileId":profile,
        "state":"connecting", "desiredState":"active", "suspensionReason":"CANCEL_REQUESTED",
        "lastConfirmed":{"state":"active","at":1}, "capture":"off", "leaseEpoch":4, "policyRevision":1,
    })
}
fn waiting_answer(profile: &str) -> Value {
    let mut reply = owner::failure(
        "Edge has not yet confirmed that the timed-out action stopped; the page may still be busy. Wait a few seconds, then use this session again. It stays open.",
        "SESSION_NOT_READY",
    );
    reply["structuredContent"]["error"]["details"]["session"] = waiting_row(profile);
    reply["structuredContent"]["retryable"] = json!(true);
    reply
}
fn status(rows: &Value) -> Value {
    json!({"structuredContent":{"version":1,"clientId":"vibework-owner","profiles":[
        {"profileId":"edge:work","connected":true}],"sessions":rows}})
}

/// Answers the chat's opens: the cancel-pending refusal until `confirmed` is set, then its live session.
fn answer_opens(core: &crate::Core, profile: &'static str) -> Arc<AtomicBool> {
    let confirmed = Arc::new(AtomicBool::new(false));
    let flag = confirmed.clone();
    test_support::answering(&core.shared, move |tool, _| {
        let live = flag.load(Ordering::SeqCst);
        if tool == "chrome_status" {
            let mut row = waiting_row(profile);
            if live {
                row["state"] = json!("active");
                row["suspensionReason"] = Value::Null;
            }
            status(&json!([row]))
        } else if live {
            json!({"structuredContent":{"sessionId":"live","profileId":profile,"state":"active"}})
        } else {
            waiting_answer(profile)
        }
    });
    confirmed
}

#[tokio::test]
async fn open_while_the_chats_own_cancel_is_pending_does_not_fence_the_chat() {
    let profile = "edge:work";
    let core = connected("cancel-pending-fence").await;
    let chrome = &core.shared.chrome_control;
    bindings::remember(chrome, "s", profile, Some("live")).unwrap();
    let confirmed = answer_opens(&core, profile);
    open(&core, profile).await.unwrap();
    assert!(
        !bindings::uncertain(chrome, "s"),
        "the open fenced the chat"
    );
    // The browser confirms the cancel; the chat's next open reuses its session.
    confirmed.store(true, Ordering::SeqCst);
    let next = open(&core, profile).await;
    assert!(next.is_ok(), "{next:?}");
    assert_eq!(
        next.unwrap()["vwMcpResult"]["structuredContent"]["sessionId"],
        "live"
    );
    core.shutdown().await;
}

#[tokio::test]
async fn open_while_the_chats_own_cancel_is_pending_keeps_the_helpers_words() {
    let profile = "edge:work";
    let core = connected("cancel-pending-words").await;
    bindings::remember(&core.shared.chrome_control, "s", profile, Some("live")).unwrap();
    let _confirmed = answer_opens(&core, profile);
    // Two opens inside the window: each says the session stays open and a short wait is the way forward, never "reconnecting"
    // and never the second-refusal "restart the browser, do not retry" answer.
    for round in 1..=2 {
        let answer = open(&core, profile).await.unwrap();
        let content = &answer["vwMcpResult"]["structuredContent"];
        assert_eq!(
            content["error"]["code"], "SESSION_NOT_READY",
            "open {round}: {answer}"
        );
        let message = content["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("stays open"), "open {round}: {answer}");
        assert!(!message.contains("reconnecting"), "open {round}: {answer}");
    }
    core.shutdown().await;
}

/// A row that carries the three cancel fields but is not this chat's own session on the requested profile is the
/// ordinary unconfirmed open: it fences the chat and keeps the reconnect wording.
#[allow(
    clippy::unwrap_used,
    reason = "test setup and the open's own answer must succeed"
)]
async fn foreign_row_still_fences(name: &str, change: impl Fn(&mut Value) + Send + Sync + 'static) {
    let profile = "edge:work";
    let core = connected(name).await;
    let chrome = &core.shared.chrome_control;
    bindings::remember(chrome, "s", profile, Some("live")).unwrap();
    test_support::answering(&core.shared, move |tool, _| {
        if tool == "chrome_status" {
            status(&json!([]))
        } else {
            let mut reply = waiting_answer(profile);
            change(&mut reply["structuredContent"]["error"]["details"]["session"]);
            reply
        }
    });
    let answer = open(&core, profile).await.unwrap();
    let message = answer["vwMcpResult"]["structuredContent"]["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(!message.contains("stays open"), "{name}: {answer}");
    assert!(
        bindings::uncertain(chrome, "s"),
        "{name}: the open did not fence the chat"
    );
    core.shutdown().await;
}

#[tokio::test]
async fn a_row_of_another_chat_still_fences() {
    foreign_row_still_fences("cancel-pending-other-chat", |row| {
        row["clientSessionId"] = json!("another-chat");
    })
    .await;
}

#[tokio::test]
async fn a_row_of_another_profile_still_fences() {
    foreign_row_still_fences("cancel-pending-other-profile", |row| {
        row["profileId"] = json!("chrome:work");
    })
    .await;
}

#[tokio::test]
async fn a_row_of_another_session_still_fences() {
    foreign_row_still_fences("cancel-pending-other-session", |row| {
        row["sessionId"] = json!("stranger");
    })
    .await;
}

#[tokio::test]
async fn a_row_never_confirmed_still_fences() {
    foreign_row_still_fences("cancel-pending-unconfirmed", |row| {
        row["lastConfirmed"] = Value::Null;
    })
    .await;
}

/// The chat closed its browser: the id stays only as an identity, so the row names a session it no longer holds.
#[tokio::test]
#[allow(
    clippy::unwrap_used,
    reason = "test setup and the open's own answer must succeed"
)]
async fn a_retired_session_of_the_same_chat_and_profile_is_not_fenced_while_its_cancel_is_pending()
{
    let profile = "edge:work";
    let core = connected("cancel-pending-retired").await;
    let chrome = &core.shared.chrome_control;
    bindings::remember(chrome, "s", profile, Some("live")).unwrap();
    bindings::close_agent(chrome, "s", profile);
    test_support::answering(&core.shared, move |tool, _| {
        if tool == "chrome_status" {
            status(&json!([]))
        } else {
            waiting_answer(profile)
        }
    });
    let answer = open(&core, profile).await.unwrap();
    let message = answer["vwMcpResult"]["structuredContent"]["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(message.contains("stays open"), "{answer}");
    // The previous turn's lease is retired, the helper still holds that session's cancel: the chat is not fenced and
    // nothing was admitted; the agent's next call goes through every check again.
    assert!(
        !bindings::uncertain(chrome, "s"),
        "the open fenced the chat"
    );
    core.shutdown().await;
}

/// One decision: an answer the fence treats as unknown is never also worded as a harmless wait.
#[tokio::test]
#[allow(
    clippy::unwrap_used,
    reason = "test setup and the open's own answer must succeed"
)]
async fn an_unknown_status_row_is_fenced_and_not_worded_as_a_wait() {
    let profile = "edge:work";
    let core = connected("cancel-pending-unknown").await;
    let chrome = &core.shared.chrome_control;
    bindings::remember(chrome, "s", profile, Some("live")).unwrap();
    test_support::answering(&core.shared, move |tool, _| {
        if tool == "chrome_status" {
            status(&json!([]))
        } else {
            let mut reply = waiting_answer(profile);
            reply["structuredContent"]["status"] = json!("unknown");
            reply
        }
    });
    let answer = open(&core, profile).await.unwrap();
    let message = answer["vwMcpResult"]["structuredContent"]["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(!message.contains("stays open"), "{answer}");
    assert!(
        bindings::uncertain(chrome, "s"),
        "the open did not fence the chat"
    );
    core.shutdown().await;
}
