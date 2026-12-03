//! Ordinary native input keeps one focus retry, independent of provider consent.
//! Drives production page scripts through the shared engine; checks pending state, effects and cancellation.
#![cfg(feature = "e2e-script")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Duration;
use support::{Rig, SESSION};
use vw_browser::{Actor, ReadOptions};

struct NoNavigation;
impl vw_browser::Navigate for NoNavigation {
    fn open<'a>(&'a self, _: &'a str, _: &'a str) -> vw_browser::NavFuture<'a> {
        Box::pin(async { Err("unexpected navigation".into()) })
    }
}

async fn page() -> (Rig, String, String) {
    page_in_world(false).await
}

async fn page_in_world(isolated: bool) -> (Rig, String, String) {
    let rig = Rig::new_in_world(isolated).await;
    rig.engine.eval("document.body.innerHTML='<label>Message<input id=message value=abcd></label><button id=target style=\"position:fixed;left:20px;top:80px;width:100px;height:40px\">Press</button>';message.setSelectionRange(4,4);window.clicks=0;target.onclick=()=>clicks++;scrollTo(0,0)").await;
    let (model, _, _) = rig
        .browser
        .observe(SESSION, ReadOptions::default())
        .await
        .unwrap();
    let id = |name: &str| {
        model
            .refs
            .iter()
            .find(|r| r.name == name)
            .unwrap()
            .id
            .clone()
    };
    let (field, button) = (id("Message"), id("Press"));
    rig.engine.focus_required.store(true, Ordering::Relaxed);
    (rig, field, button)
}

async fn act(rig: &Rig, request: Value) -> Result<Value, vw_browser::ActError> {
    rig.browser
        .act(
            SESSION,
            vw_browser::parse(&request).unwrap(),
            Actor::Agent,
            &NoNavigation,
        )
        .await
}

async fn queued(rig: &Rig, request: Value) {
    let reply = act(rig, request).await;
    assert!(
        reply.as_ref().is_ok_and(|reply| reply["pending"] == true),
        "a focus refusal that promises a retry must queue it: {reply:?}"
    );
    assert!(
        rig.browser
            .sessions()
            .state(SESSION)
            .pending_native_click
            .is_some()
    );
    assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 0);
}

async fn finished(rig: &Rig) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while rig
            .browser
            .sessions()
            .state(SESSION)
            .pending_native_click
            .is_some()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_coordinate_focus_refusal_queues_and_fronting_runs_once() {
    let (rig, _, button) = page().await;
    let request = json!({"action":"click","ref":button,"x":50,"y":100});
    queued(&rig, request.clone()).await;
    assert!(
        act(&rig, request)
            .await
            .unwrap_err()
            .text
            .contains("already waiting")
    );
    rig.engine.focus_required.store(false, Ordering::Relaxed);
    finished(&rig).await;
    tokio::time::sleep(Duration::from_millis(550)).await;
    assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 1);
    assert_eq!(rig.engine.eval("clicks").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_typing_focus_refusal_queues_and_fronting_types_once() {
    for action in ["type", "insert_text"] {
        let (rig, field, _) = page().await;
        queued(&rig, json!({"action":action,"ref":field,"text":"!"})).await;
        assert_eq!(rig.engine.eval("message.value").await, "abcd");
        rig.engine.focus_required.store(false, Ordering::Relaxed);
        finished(&rig).await;
        tokio::time::sleep(Duration::from_millis(550)).await;
        assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 1);
        assert_eq!(
            rig.engine.eval("message.value").await,
            if action == "type" { "!" } else { "abcd!" }
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_focus_survives_turn_completion_and_stays_visible() {
    let (rig, _, button) = page().await;
    queued(&rig, json!({"action":"click","ref":button,"x":50,"y":100})).await;
    rig.browser.sessions().cancel_confirmations(SESSION);
    assert!(
        rig.browser
            .sessions()
            .state(SESSION)
            .pending_native_click
            .is_some(),
        "turn completion must not hide the promised retry"
    );
    rig.engine.focus_required.store(false, Ordering::Relaxed);
    finished(&rig).await;
    assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 1);
    assert_eq!(rig.engine.eval("clicks").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_stop_and_new_turn_cancel_pending_click_and_typing() {
    for action in ["click", "type", "insert_text"] {
        for cancel in ["pause", "stop", "new turn"] {
            let (rig, field, button) = page().await;
            queued(
                &rig,
                if action == "click" {
                    json!({"action":action,"ref":button,"x":50,"y":100})
                } else {
                    json!({"action":action,"ref":field,"text":"!"})
                },
            )
            .await;
            let sessions = rig.browser.sessions();
            if cancel == "stop" {
                sessions.stop(SESSION);
            } else {
                sessions.cancel_actions(SESSION);
            }
            if cancel == "new turn" {
                sessions.resume(SESSION);
            }
            rig.engine.focus_required.store(false, Ordering::Relaxed);
            finished(&rig).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(
                rig.engine.native_clicks.load(Ordering::Relaxed),
                0,
                "{action}: {cancel}"
            );
            assert_eq!(rig.engine.eval("clicks").await, 0);
            assert_eq!(rig.engine.eval("message.value").await, "abcd");
            assert_eq!(sessions.state(SESSION).stopped, cancel == "stop");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replaced_target_while_waiting_never_receives_the_click() {
    let (rig, _, button) = page().await;
    queued(&rig, json!({"action":"click","ref":button,"x":50,"y":100})).await;
    rig.engine
        .eval("target.replaceWith(target.cloneNode(true))")
        .await;
    rig.engine.focus_required.store(false, Ordering::Relaxed);
    finished(&rig).await;
    assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 0);
    assert_eq!(rig.engine.eval("clicks").await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_or_debug_click_does_not_promise_an_unqueued_retry() {
    for by in [Actor::User, Actor::DebugApi] {
        let (rig, _, button) = page().await;
        let action =
            vw_browser::parse(&json!({"action":"click","ref":button,"x":50,"y":100})).unwrap();
        let error = rig
            .browser
            .act(SESSION, action, by, &NoNavigation)
            .await
            .unwrap_err();
        assert!(!error.text.contains("try once"), "{by:?}: {}", error.text);
        assert!(
            rig.browser
                .sessions()
                .state(SESSION)
                .pending_native_click
                .is_none()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_coordinates_and_native_ref_variants_keep_one_retry() {
    for native_ref in [false, true] {
        let (rig, _, button) = page().await;
        queued(
            &rig,
            if native_ref {
                json!({"action":"page.double_click","ref":button})
            } else {
                json!({"action":"click","x":50,"y":100})
            },
        )
        .await;
        rig.engine.focus_required.store(false, Ordering::Relaxed);
        finished(&rig).await;
        assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 1);
        assert_eq!(
            rig.engine.eval("clicks").await,
            if native_ref { 2 } else { 1 }
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_typing_is_queued_but_missing_inputs_never_are() {
    let (rig, field, _) = page().await;
    for request in [
        json!({"action":"type","text":"x"}),
        json!({"action":"type","ref":field}),
        json!({"action":"click","x":50}),
        json!({"action":"click","ref":""}),
    ] {
        assert!(vw_browser::parse(&request).is_err(), "{request}");
        assert!(
            rig.browser
                .sessions()
                .state(SESSION)
                .pending_native_click
                .is_none()
        );
    }
    queued(&rig, json!({"action":"type","ref":field,"text":""})).await;
    rig.engine.focus_required.store(false, Ordering::Relaxed);
    finished(&rig).await;
    assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 1);
    assert_eq!(rig.engine.eval("message.value").await, "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_chat_cancel_does_not_cancel_the_waiting_chat() {
    let (rig, _, button) = page().await;
    queued(&rig, json!({"action":"click","ref":button,"x":50,"y":100})).await;
    let other = "other-chat";
    let sessions = rig.browser.sessions();
    drop(sessions.begin(other, Actor::Agent));
    sessions.cancel_actions(other);
    sessions.stop(other);
    sessions.resume(other);
    assert!(sessions.state(SESSION).pending_native_click.is_some());
    assert!(sessions.state(other).pending_native_click.is_none());
    rig.engine.focus_required.store(false, Ordering::Relaxed);
    finished(&rig).await;
    assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 1);
    assert_eq!(rig.engine.eval("clicks").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deferred_input_with_a_lost_receipt_cannot_be_replayed() {
    let (rig, _, button) = page_in_world(true).await;
    let request = json!({"action":"click","ref":button,"x":50,"y":100});
    queued(&rig, request.clone()).await;
    rig.engine.unreadable_receipt.store(true, Ordering::Relaxed);
    rig.engine.focus_required.store(false, Ordering::Relaxed);
    finished(&rig).await;
    assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 1);
    rig.engine
        .unreadable_receipt
        .store(false, Ordering::Relaxed);
    rig.browser
        .observe(SESSION, ReadOptions::default())
        .await
        .unwrap();
    let error = act(&rig, request)
        .await
        .expect_err("deferred input with unknown receipt was replayed");
    assert!(error.text.contains("unresolved outcome"), "{error:?}");
    assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unbound_key_does_not_wait_to_type_into_a_different_focused_field() {
    let (rig, _, _) = page().await;
    rig.engine.eval("message.focus()").await;
    let error = act(&rig, json!({"action":"press","key":"!"}))
        .await
        .unwrap_err();
    assert!(!error.text.contains("try once"), "{error:?}");
    assert!(
        rig.browser
            .sessions()
            .state(SESSION)
            .pending_native_click
            .is_none()
    );
    assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn permission_revoked_while_waiting_prevents_native_input() {
    use std::sync::{Arc, atomic::AtomicBool};
    struct Admission(AtomicBool);
    impl vw_browser::delegation::DelegationAuthorizer for Admission {
        fn page_authorized(&self, _: &str, _: Actor) -> bool {
            self.0.load(Ordering::Relaxed)
        }
    }
    let (rig, _, button) = page().await;
    let admission = Arc::new(Admission(AtomicBool::new(true)));
    rig.browser.set_delegation_authorizer(admission.clone());
    queued(&rig, json!({"action":"click","ref":button,"x":50,"y":100})).await;
    admission.0.store(false, Ordering::Relaxed);
    rig.engine.focus_required.store(false, Ordering::Relaxed);
    finished(&rig).await;
    assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 0);
    assert_eq!(rig.engine.eval("clicks").await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_rule_callback_is_rechecked_before_click_and_typing() {
    use std::sync::{Arc, atomic::AtomicBool};
    struct Rule(Arc<AtomicBool>);
    impl vw_browser::delegation::DelegationAuthorizer for Rule {
        fn pending_rule_check(&self, _: &str) -> Option<vw_browser::delegation::PendingRuleCheck> {
            let allowed = self.0.clone();
            Some(Arc::new(move || {
                if allowed.load(Ordering::Relaxed) {
                    Ok(())
                } else {
                    Err(
                        "Not run: the user's browser rule changed. Ask the user to try again."
                            .into(),
                    )
                }
            }))
        }
    }
    for action in ["click", "type", "insert_text"] {
        let (rig, field, button) = page().await;
        let allowed = Arc::new(AtomicBool::new(true));
        rig.browser
            .set_delegation_authorizer(Arc::new(Rule(allowed.clone())));
        let request = if action == "click" {
            json!({"action":action,"ref":button,"x":50,"y":100})
        } else {
            json!({"action":action,"ref":field,"text":"changed"})
        };
        queued(&rig, request).await;
        allowed.store(false, Ordering::Relaxed);
        rig.engine.focus_required.store(false, Ordering::Relaxed);
        finished(&rig).await;
        assert_eq!(
            rig.engine.native_clicks.load(Ordering::Relaxed),
            0,
            "{action}"
        );
        assert_eq!(rig.engine.eval("clicks").await, 0, "{action}");
        assert_eq!(rig.engine.eval("message.value").await, "abcd", "{action}");
    }
}

/// The rule an act is authorized under is captured before its first attempt, once: a rule that changes from none to
/// Ask while the first attempt runs must still be seen by the queued retry's check. Capturing only when the retry
/// is queued (after the focus refusal) would take the new rule as the starting one and miss that change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_starting_rule_is_captured_before_the_first_attempt_and_only_once() {
    use std::sync::{Arc, Mutex};
    struct Rule {
        engine: Arc<support::PageEngine>,
        refusals_at_capture: Mutex<Vec<u64>>,
    }
    impl vw_browser::delegation::DelegationAuthorizer for Rule {
        fn pending_rule_check(&self, _: &str) -> Option<vw_browser::delegation::PendingRuleCheck> {
            self.refusals_at_capture
                .lock()
                .unwrap()
                .push(self.engine.focus_refusals.load(Ordering::Relaxed));
            None
        }
    }
    for request in ["click", "type"] {
        let (rig, field, button) = page().await;
        let rule = Arc::new(Rule {
            engine: rig.engine.clone(),
            refusals_at_capture: Mutex::new(Vec::new()),
        });
        rig.browser.set_delegation_authorizer(rule.clone());
        let request = if request == "click" {
            json!({"action":"click","ref":button,"x":50,"y":100})
        } else {
            json!({"action":"type","ref":field,"text":"changed"})
        };
        queued(&rig, request).await;
        assert_eq!(
            *rule.refusals_at_capture.lock().unwrap(),
            vec![0],
            "the rule is captured once, before the window refused the first attempt"
        );
        rig.engine.focus_required.store(false, Ordering::Relaxed);
        finished(&rig).await;
    }
}

/// An authorizer that could not find the rule for the page hands back the failing check: the agent act is refused with
/// the rule sentence before any effect, and the page is untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_act_whose_rule_cannot_be_found_is_refused_before_any_effect() {
    use std::sync::Arc;
    struct NoRule;
    impl vw_browser::delegation::DelegationAuthorizer for NoRule {
        fn pending_rule_check(&self, _: &str) -> Option<vw_browser::delegation::PendingRuleCheck> {
            Some(vw_browser::delegation::rule_check_unavailable())
        }
    }
    let (rig, _field, button) = page().await;
    rig.engine.focus_required.store(false, Ordering::Relaxed);
    rig.browser.set_delegation_authorizer(Arc::new(NoRule));
    let reply = act(&rig, json!({"action":"click","ref":button,"x":50,"y":100})).await;
    let error = reply.expect_err("the unchecked rule refuses the act");
    assert_eq!(error.text, vw_browser::delegation::RULE_CHECK_FAILED);
    assert!(error.text.starts_with("Not run:"));
    assert_eq!(rig.engine.native_clicks.load(Ordering::Relaxed), 0);
    assert_eq!(rig.engine.eval("clicks").await, 0);
}
