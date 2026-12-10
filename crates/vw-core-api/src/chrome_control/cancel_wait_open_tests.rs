//! The next turn's open while the cancel of the chat's own earlier read is still pending (the previous turn's lease is
//! already retired): the agent gets the helper's retryable words, the chat is not fenced, nothing is admitted and nothing
//! retries; the following call opens normally once the cancel settled. Any other answer keeps today's fence.
use crate::chrome_control::{
    owner,
    profile_binding_tests::{connected, open},
    profile_bindings as bindings, test_support,
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

const PROFILE: &str = "edge:work";

fn waiting_row() -> Value {
    json!({
        "sessionId":"live", "clientId":"vibework-owner", "clientSessionId":"s", "profileId":PROFILE,
        "state":"connecting", "desiredState":"active", "suspensionReason":"CANCEL_REQUESTED",
        "lastConfirmed":{"state":"active","at":1}, "capture":"off", "leaseEpoch":4, "policyRevision":1,
    })
}
fn waiting_answer(change: &(dyn Fn(&mut Value) + Send + Sync)) -> Value {
    let mut reply = owner::failure(
        "Edge has not yet confirmed that the timed-out action stopped; the page may still be busy. Wait a few seconds, then use this session again. It stays open.",
        "SESSION_NOT_READY",
    );
    reply["structuredContent"]["error"]["details"]["session"] = waiting_row();
    reply["structuredContent"]["retryable"] = json!(true);
    change(&mut reply["structuredContent"]["error"]["details"]["session"]);
    reply
}
fn status() -> Value {
    json!({"structuredContent":{"version":1,"clientId":"vibework-owner","profiles":[
        {"profileId":PROFILE,"connected":true}],"sessions":[]}})
}

fn lease_count(chrome: &crate::chrome_control::ChromeControl) -> usize {
    use vw_platform::sync::LockRecover;
    chrome
        .bindings
        .lock_or_recover()
        .leases
        .get("s")
        .map_or(0, Vec::len)
}

/// The chat had a lease on "live" in its previous turn and closed it (the identity stays as a retired id).
#[allow(clippy::unwrap_used, reason = "test setup must succeed")]
async fn waiting_core(name: &str) -> crate::Core {
    let core = connected(name).await;
    let chrome = &core.shared.chrome_control;
    bindings::remember(chrome, "s", PROFILE, Some("live")).unwrap();
    bindings::close_agent(chrome, "s", PROFILE);
    core
}

/// The chat had a lease on "live" in its previous turn and closed it (the identity stays as a retired id). The helper
/// answers `waits` opens with the cancel-pending refusal (shaped by `change`), then with the active session.
#[allow(
    clippy::unwrap_used,
    reason = "test setup and the open's own answer must succeed"
)]
async fn next_turn(
    name: &str,
    waits: usize,
    change: impl Fn(&mut Value) + Send + Sync + 'static,
) -> (Result<Value, String>, usize, bool, usize) {
    let core = connected(name).await;
    let chrome = &core.shared.chrome_control;
    bindings::remember(chrome, "s", PROFILE, Some("live")).unwrap();
    bindings::close_agent(chrome, "s", PROFILE);
    let opens = Arc::new(AtomicUsize::new(0));
    let seen = opens.clone();
    test_support::answering(&core.shared, move |tool, _| {
        if tool == "chrome_status" {
            status()
        } else if seen.fetch_add(1, Ordering::SeqCst) < waits {
            waiting_answer(&change)
        } else {
            json!({"structuredContent":{"sessionId":"live","profileId":PROFILE,"state":"active"}})
        }
    });
    let answer = open(&core, PROFILE).await;
    let fenced = bindings::uncertain(chrome, "s");
    let count = opens.load(Ordering::SeqCst);
    let leases = lease_count(chrome);
    core.shutdown().await;
    (answer, count, fenced, leases)
}

#[tokio::test]
async fn the_windows_sequence_turn_two_is_told_to_retry_turn_three_opens() {
    let core = waiting_core("cwo-turns").await;
    let chrome = &core.shared.chrome_control;
    let settled = Arc::new(AtomicUsize::new(0));
    let opens = Arc::new(AtomicUsize::new(0));
    let (flag, seen) = (settled.clone(), opens.clone());
    test_support::answering(&core.shared, move |tool, _| {
        if tool == "chrome_status" {
            return status();
        }
        seen.fetch_add(1, Ordering::SeqCst);
        if flag.load(Ordering::SeqCst) == 0 {
            waiting_answer(&|_| {})
        } else {
            json!({"structuredContent":{"sessionId":"live","profileId":PROFILE,"state":"active"}})
        }
    });
    // Turn 2: the open meets the chat's own pending cancel.
    let started = std::time::Instant::now();
    let second = open(&core, PROFILE).await.unwrap();
    let content = &second["vwMcpResult"]["structuredContent"];
    assert_eq!(content["error"]["code"], "SESSION_NOT_READY", "{second}");
    let message = content["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("stays open"), "{second}");
    assert!(!message.contains("reconnecting"), "{second}");
    assert!(!bindings::uncertain(chrome, "s"), "the chat was fenced");
    assert_eq!(opens.load(Ordering::SeqCst), 1, "nothing retries");
    assert_eq!(lease_count(chrome), 0, "nothing was admitted");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "no waiting inside the open"
    );
    // Turn 3: the cancel settled.
    settled.store(1, Ordering::SeqCst);
    let third = open(&core, PROFILE).await.unwrap();
    assert_eq!(
        third["vwMcpResult"]["structuredContent"]["sessionId"], "live",
        "{third}"
    );
    assert_eq!(lease_count(chrome), 1);
    core.shutdown().await;
}

#[tokio::test]
async fn an_already_fenced_chat_stays_refused_without_reaching_the_helper() {
    let core = waiting_core("cwo-fenced").await;
    let chrome = &core.shared.chrome_control;
    let opens = Arc::new(AtomicUsize::new(0));
    let seen = opens.clone();
    test_support::answering(&core.shared, move |tool, _| {
        if tool == "chrome_status" {
            return status();
        }
        seen.fetch_add(1, Ordering::SeqCst);
        // A never-confirmed start: fenced as today.
        waiting_answer(&|row| row["lastConfirmed"] = Value::Null)
    });
    let _ = open(&core, PROFILE).await;
    assert!(
        bindings::uncertain(chrome, "s"),
        "the unconfirmed start fenced the chat"
    );
    assert!(
        open(&core, PROFILE).await.is_err(),
        "the fenced chat is refused"
    );
    assert_eq!(
        opens.load(Ordering::SeqCst),
        1,
        "the refusal never reached the helper"
    );
    core.shutdown().await;
}

async fn gets_today_unchanged(
    name: &str,
    fenced_after: bool,
    change: impl Fn(&mut Value) + Send + Sync + 'static,
) {
    let (answer, opens, fenced, _) = next_turn(name, usize::MAX, change).await;
    let answer = answer.map(|value| value.to_string()).unwrap_or_default();
    assert_eq!(opens, 1, "{name}: nothing retries");
    assert_eq!(fenced, fenced_after, "{name}: the fence is today's");
    assert!(
        !answer.contains("\"message\":\"The browser has not yet confirmed"),
        "{name}: not the own-session sentence: {answer}"
    );
}

#[tokio::test]
async fn another_chats_row_keeps_todays_fence_and_words() {
    gets_today_unchanged("cwo-other-chat", true, |row| {
        row["clientSessionId"] = json!("another");
    })
    .await;
}

#[tokio::test]
async fn another_profiles_row_keeps_todays_fence_and_words() {
    gets_today_unchanged("cwo-other-profile", true, |row| {
        row["profileId"] = json!("chrome:work");
    })
    .await;
}

#[tokio::test]
async fn an_unknown_session_keeps_todays_fence_and_words() {
    gets_today_unchanged("cwo-stranger", true, |row| {
        row["sessionId"] = json!("stranger");
    })
    .await;
}

#[tokio::test]
async fn an_ended_row_keeps_todays_fence_and_words() {
    gets_today_unchanged("cwo-ended", false, |row| {
        row["state"] = json!("disconnected");
    })
    .await;
}

#[tokio::test]
async fn a_never_confirmed_row_keeps_todays_fence_and_words() {
    gets_today_unchanged("cwo-never-confirmed", true, |row| {
        row["lastConfirmed"] = Value::Null;
    })
    .await;
}

#[tokio::test]
async fn an_unknown_status_keeps_todays_fence() {
    let core = waiting_core("cwo-unknown").await;
    let opens = Arc::new(AtomicUsize::new(0));
    let seen = opens.clone();
    test_support::answering(&core.shared, move |tool, _| {
        if tool == "chrome_status" {
            return status();
        }
        seen.fetch_add(1, Ordering::SeqCst);
        let mut reply = waiting_answer(&|_| {});
        reply["structuredContent"]["status"] = json!("unknown");
        reply
    });
    let _ = open(&core, PROFILE).await;
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    assert!(bindings::uncertain(&core.shared.chrome_control, "s"));
    core.shutdown().await;
}

/// The agent names the browser, not the profile (`profileId: "edge"`): the Windows rig's programs do, and the chat has no
/// person-picked profile. The row names the profile id; the chat's identity record for that session says which profile and
/// browser it is. (A direct check of the qualifier: the checked gateway resolves a bare name against the person's pick.)
#[tokio::test]
async fn the_qualifier_accepts_a_bare_browser_name_of_the_sessions_own_browser() {
    let core = waiting_core("cwo-bare-names").await;
    let chrome = &core.shared.chrome_control;
    let answer = waiting_answer(&|_| {});
    let asked =
        |requested: Option<&str>| bindings::own_cancel_pending(chrome, "s", requested, &answer);
    for yes in [
        None,
        Some("edge"),
        Some(vw_vocabulary::texts::EDGE_NAME),
        Some(PROFILE),
    ] {
        assert!(asked(yes), "{yes:?} names this session's browser/profile");
    }
    for no in [
        Some("chrome"),
        Some("firefox"),
        Some("edge:another"),
        Some("chrome:work"),
    ] {
        assert!(!asked(no), "{no:?} is not this session");
    }
    core.shutdown().await;
}

/// An own known session reported connecting for a reason that is not a cancel (the helper's other holds): nothing new was
/// created, so no fence; the agent still gets the ordinary retryable "try again" answer.
#[tokio::test]
async fn an_own_known_session_connecting_for_another_reason_is_not_fenced() {
    let (answer, opens, fenced, leases) = next_turn("cwo-other-reason", usize::MAX, |row| {
        row["suspensionReason"] = json!("CONTROL_FENCE");
    })
    .await;
    assert!(answer.is_ok(), "{answer:?}");
    assert_eq!(opens, 1);
    assert!(
        !fenced,
        "an existing session of this chat is not an unknown start"
    );
    assert_eq!(leases, 0);
}
