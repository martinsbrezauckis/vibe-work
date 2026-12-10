//! The cancel-pending exemption through the checked gateway with the agent naming the browser ("edge"), also with two Edge
//! profiles: it applies only to the session this chat's identity holds on its own profile; any other row keeps the fence.
use crate::chrome_control::{
    edge_agent_tests, gateway, owner, profile_bindings as bindings, test_support,
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

const WORK: &str = "edge:work";
const HOME: &str = "edge:home";

fn row(id: &str, profile: &str) -> Value {
    json!({
        "sessionId":id, "clientId":"vibework-owner", "clientSessionId":"g", "profileId":profile,
        "state":"connecting", "desiredState":"active", "suspensionReason":"CANCEL_REQUESTED",
        "lastConfirmed":{"state":"active","at":1}, "capture":"off", "leaseEpoch":4, "policyRevision":1,
    })
}
fn waiting(session: Value) -> Value {
    let mut reply = owner::failure(
        "Edge has not yet confirmed that the timed-out action stopped; the page may still be busy. Wait a few seconds, then use this session again. It stays open.",
        "SESSION_NOT_READY",
    );
    reply["structuredContent"]["error"]["details"]["session"] = session;
    reply["structuredContent"]["retryable"] = json!(true);
    reply
}
fn status() -> Value {
    json!({"structuredContent":{"version":1,"clientId":"vibework-owner","profiles":[
        {"profileId":WORK,"connected":true},{"profileId":HOME,"connected":true}],"sessions":[]}})
}

struct Run {
    answer: Result<Value, String>,
    opens: usize,
    fenced: bool,
    leases: usize,
}

/// Chat "g" held session "live" on edge:work in its previous turn (lease since retired, identity kept) while a second Edge
/// profile exists; its read timed out. `reply` is what the helper answers the next open with; `profile` the agent's words.
#[allow(clippy::unwrap_used, reason = "test setup must succeed")]
async fn next_open(name: &str, profile: &str, reply: Value) -> Run {
    next_open_with(name, profile, reply, true).await
}

/// `picked` false: the chat has no profile the person picked (the Windows rig's chat), so a bare name stays a bare name.
#[allow(clippy::unwrap_used, reason = "test setup must succeed")]
async fn next_open_with(name: &str, profile: &str, reply: Value, picked: bool) -> Run {
    let core = edge_agent_tests::fixture(
        name,
        json!([
            {"profileId":WORK,"name":"Work","connected":true},
            {"profileId":HOME,"name":"Home","connected":true}
        ]),
    )
    .await;
    core.chrome_control(
        crate::Origin::Ui,
        crate::chrome_control::ChromeControlRequest::SetDefaultProfile {
            profile_id: WORK.into(),
        },
    )
    .await
    .unwrap();
    let chrome = &core.shared.chrome_control;
    test_support::chat(&core.shared, "g");
    bindings::remember(chrome, "g", WORK, Some("live")).unwrap();
    bindings::close_agent(chrome, "g", WORK);
    if !picked {
        use vw_platform::sync::LockRecover;
        chrome.chat_profiles.lock_or_recover().remove("g");
    }
    let opens = Arc::new(AtomicUsize::new(0));
    let seen = opens.clone();
    test_support::answering(&core.shared, move |tool, _| {
        if tool == "chrome_status" {
            return status();
        }
        seen.fetch_add(1, Ordering::SeqCst);
        reply.clone()
    });
    let answer = gateway::call(
        &core.shared,
        "g",
        "chrome_session",
        json!({"action":"open","profileId":profile}),
    )
    .await;
    let run = Run {
        answer,
        opens: opens.load(Ordering::SeqCst),
        fenced: bindings::uncertain(chrome, "g"),
        leases: {
            use vw_platform::sync::LockRecover;
            chrome
                .bindings
                .lock_or_recover()
                .leases
                .get("g")
                .map_or(0, Vec::len)
        },
    };
    core.shutdown().await;
    run
}

fn says_stays_open(answer: &Result<Value, String>) -> bool {
    answer.as_ref().is_ok_and(|value| {
        value["vwMcpResult"]["structuredContent"]["error"]["message"]
            .as_str()
            .is_some_and(|text| text.contains("stays open"))
    })
}

#[tokio::test]
async fn a_bare_edge_open_during_the_own_pending_cancel_is_answered_with_the_helpers_words_and_not_fenced()
 {
    for (name, asked) in [
        ("cgn-edge", "edge"),
        ("cgn-label", vw_vocabulary::texts::EDGE_NAME),
    ] {
        let run = next_open(name, asked, waiting(row("live", WORK))).await;
        assert!(says_stays_open(&run.answer), "{asked}: {:?}", run.answer);
        assert!(!run.fenced, "{asked}: the chat was fenced");
        assert_eq!(run.opens, 1, "{asked}: one helper open");
        assert_eq!(run.leases, 0, "{asked}: nothing admitted");
    }
}

#[tokio::test]
async fn with_two_edge_profiles_only_the_chats_own_session_on_its_own_profile_is_exempt() {
    // The other Edge profile's session (a foreign id), this chat's id claimed on the other profile, and a foreign id on
    // the chat's own profile: each keeps today's fence and never gets the own-session sentence.
    for (name, reply) in [
        ("cgn-home-row", waiting(row("live-home", HOME))),
        ("cgn-live-on-home", waiting(row("live", HOME))),
        ("cgn-foreign-on-work", waiting(row("stranger", WORK))),
    ] {
        let run = next_open(name, "edge", reply).await;
        assert!(!says_stays_open(&run.answer), "{name}: {:?}", run.answer);
        assert!(run.fenced, "{name}: the fence stays");
        assert_eq!(run.opens, 1, "{name}");
        assert_eq!(run.leases, 0, "{name}");
    }
}

/// "Microsoft Edge" is the helper's name for the browser, not one of the gateway's accepted bare names: it never earns the
/// exemption (today's behaviour), whatever the gateway does with it.
#[tokio::test]
async fn the_name_microsoft_edge_never_earns_the_exemption() {
    let run = next_open(
        "cgn-microsoft",
        "Microsoft Edge",
        waiting(row("live", WORK)),
    )
    .await;
    assert!(!says_stays_open(&run.answer), "{:?}", run.answer);
    assert!(run.opens <= 1);
    assert_eq!(run.leases, 0);
}

/// The Windows rig's chat: nobody picked a profile for it, so the agent's bare "edge" reaches the exemption as a bare name
/// and only the identity record can tie it to the session.
#[tokio::test]
async fn a_bare_edge_open_of_a_chat_without_a_picked_profile_is_exempt_through_its_identity_record()
{
    let run = next_open_with("cgn-unpicked", "edge", waiting(row("live", WORK)), false).await;
    assert!(says_stays_open(&run.answer), "{:?}", run.answer);
    assert!(!run.fenced, "the chat was fenced");
    assert_eq!(run.opens, 1);
    assert_eq!(run.leases, 0);
}
