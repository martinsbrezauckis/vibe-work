//! A Stop (or an ended turn) that arrives while an agent act runs in the built-in browser: an act that can change
//! something and has reached its first step says its outcome is unknown, because it may have had its effect. A pure
//! wait, and any act that has not reached that step, keep the "Not run" text. Barriers: before the first step, a pure
//! wait, right after the click was dispatched, and a page script that never answers.
#![cfg(feature = "e2e-script")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;
use serde_json::{Value, json};
use std::time::Duration;
use support::{Rig, SESSION};
use vw_browser::{ActError, Actor, Outcome, ReadOptions};

struct NoNavigation;
impl vw_browser::Navigate for NoNavigation {
    fn open<'a>(&'a self, _: &'a str, _: &'a str) -> vw_browser::NavFuture<'a> {
        Box::pin(async { Err("unexpected navigation".into()) })
    }
}

async fn page() -> (Rig, String) {
    let rig = Rig::new().await;
    rig.engine.eval("document.body.innerHTML='<button id=target style=\"position:fixed;left:20px;top:80px;width:100px;height:40px\">Press</button>';window.clicks=0;target.onclick=()=>clicks++").await;
    let (model, _, _) = rig
        .browser
        .observe(SESSION, ReadOptions::default())
        .await
        .unwrap();
    let button = model
        .refs
        .iter()
        .find(|r| r.name == "Press")
        .unwrap()
        .id
        .clone();
    (rig, button)
}

async fn act(rig: &Rig, request: Value) -> Result<Value, ActError> {
    rig.browser
        .act(
            SESSION,
            vw_browser::parse(&request).unwrap(),
            Actor::Agent,
            &NoNavigation,
        )
        .await
}

/// Stops the session `after` this long, from another task.
fn stop_later(rig: &Rig, after: Duration) -> tokio::task::JoinHandle<()> {
    let sessions = rig.browser.sessions().clone();
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        sessions.stop(SESSION);
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_before_the_act_starts_keeps_the_not_run_text() {
    let (rig, button) = page().await;
    rig.browser.sessions().stop(SESSION);
    let error = act(&rig, json!({"action":"click","ref":button}))
        .await
        .unwrap_err();
    assert_eq!(error.text, vw_browser::STOPPED);
    assert_eq!(rig.engine.eval("clicks").await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_during_a_pure_wait_keeps_the_not_run_text() {
    let (rig, _) = page().await;
    let stop = stop_later(&rig, Duration::from_millis(300));
    let error = act(&rig, json!({"action":"wait","ms":8000}))
        .await
        .unwrap_err();
    stop.await.unwrap();
    assert_eq!(error.outcome, Outcome::Stopped);
    assert_eq!(error.text, vw_browser::STOPPED, "{error:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_right_after_a_click_was_dispatched_says_the_outcome_is_unknown() {
    let (rig, button) = page().await;
    let sessions = rig.browser.sessions().clone();
    *rig.engine.on_click.lock().unwrap() = Some(Box::new(move || sessions.stop(SESSION)));
    let error = act(&rig, json!({"action":"click","ref":button}))
        .await
        .unwrap_err();
    assert_eq!(error.outcome, Outcome::Stopped);
    assert_eq!(error.text, vw_browser::STOPPED_UNCONFIRMED, "{error:?}");
    assert!(error.text.starts_with("Outcome unknown:"));
    assert_eq!(
        rig.engine.eval("clicks").await,
        1,
        "the click had its effect, so the reply may not say it did not run"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_while_a_page_script_never_answers_says_the_outcome_is_unknown() {
    let (rig, _) = page().await;
    let stop = stop_later(&rig, Duration::from_millis(500));
    let error = act(
        &rig,
        json!({"action":"raw.execute","expression":"window.started = true; new Promise(() => {})"}),
    )
    .await
    .unwrap_err();
    stop.await.unwrap();
    assert_eq!(error.outcome, Outcome::Stopped);
    assert_eq!(error.text, vw_browser::STOPPED_UNCONFIRMED, "{error:?}");
    assert_eq!(
        rig.engine.eval("window.started === true").await,
        json!(true)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_ends_while_an_act_runs_says_the_outcome_is_unknown_for_a_script_and_not_run_for_a_wait()
 {
    for (request, expected) in [
        (
            json!({"action":"raw.execute","expression":"new Promise(() => {})"}),
            vw_browser::CANCELED_UNCONFIRMED,
        ),
        (
            json!({"action":"wait","ms":8000}),
            "Not run: this browser act was canceled because its turn ended or was replaced.",
        ),
    ] {
        let (rig, _) = page().await;
        let sessions = rig.browser.sessions().clone();
        let end = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            sessions.cancel_actions(SESSION);
        });
        let error = act(&rig, request.clone()).await.unwrap_err();
        end.await.unwrap();
        assert_eq!(error.text, expected, "{request}: {error:?}");
    }
}

/// A Stop that comes after the act has finished normally does not change its result.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_after_the_act_finished_does_not_change_its_result() {
    let (rig, button) = page().await;
    let result = act(&rig, json!({"action":"click","ref":button})).await;
    rig.browser.sessions().stop(SESSION);
    let receipt = result.expect("the click finished before the Stop");
    assert_eq!(rig.engine.eval("clicks").await, 1);
    assert!(receipt.get("error").is_none(), "{receipt}");
}

/// The state belongs to one act: a click of the same chat that already had its effect does not make a pure wait that
/// runs at the same time say its outcome is unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_act_of_the_same_chat_does_not_inherit_the_state_of_the_first() {
    let (rig, button) = page().await;
    let browser = rig.browser.clone();
    let wait = tokio::spawn(async move {
        browser
            .act(
                SESSION,
                vw_browser::parse(&json!({"action":"wait","ms":8000})).unwrap(),
                Actor::Agent,
                &NoNavigation,
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    act(&rig, json!({"action":"click","ref":button}))
        .await
        .expect("the click finishes while the wait runs");
    assert_eq!(rig.engine.eval("clicks").await, 1);
    rig.browser.sessions().stop(SESSION);
    let error = wait.await.unwrap().unwrap_err();
    assert_eq!(error.text, vw_browser::STOPPED, "{error:?}");
}
