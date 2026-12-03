//! Cancellation barriers for a page script with visible effects and an outstanding answer.
#![cfg(feature = "e2e-script")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;
use serde_json::{Value, json};
use std::time::Duration;
use support::{Rig, SESSION};
use vw_browser::Actor;

struct NoNavigation;
impl vw_browser::Navigate for NoNavigation {
    fn open<'a>(&'a self, _: &'a str, _: &'a str) -> vw_browser::NavFuture<'a> {
        Box::pin(async { Err("unexpected navigation".into()) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_between_page_steps_reports_an_unknown_outcome() {
    let rig = Rig::new().await;
    let browser = rig.browser.clone();
    let work = tokio::spawn(async move {
        let action = vw_browser::parse(&json!({"action":"raw.execute","expression":
            "new Promise(resolve => { window.firstStep = 1; window.finishStep = () => { window.secondStep = 1; resolve('done'); }; })"})).expect("valid action");
        browser
            .act(SESSION, action, Actor::Agent, &NoNavigation)
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if rig.engine.eval("window.firstStep === 1").await == Value::Bool(true) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first step reached");
    assert_eq!(
        rig.engine.eval("window.secondStep === 1").await,
        Value::Bool(false)
    );
    rig.browser.sessions().stop(SESSION);
    let error = work.await.expect("act task").expect_err("stopped act");
    assert!(error.text.starts_with("Outcome unknown:"), "{error:?}");
    assert_eq!(
        rig.engine.eval("window.secondStep === 1").await,
        Value::Bool(false)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_after_the_last_page_effect_before_the_answer_is_unknown() {
    let rig = Rig::new().await;
    let browser = rig.browser.clone();
    let work = tokio::spawn(async move {
        let action = vw_browser::parse(&json!({"action":"raw.execute","expression":
            "new Promise(() => { window.finalEffect = (window.finalEffect || 0) + 1; })"}))
        .expect("valid action");
        browser
            .act(SESSION, action, Actor::Agent, &NoNavigation)
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if rig.engine.eval("window.finalEffect === 1").await == Value::Bool(true) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("last page effect reached before the answer");
    rig.browser.sessions().stop(SESSION);
    let error = work.await.expect("act task").expect_err("stopped act");
    assert!(error.text.starts_with("Outcome unknown:"), "{error:?}");
    assert_eq!(rig.engine.eval("window.finalEffect").await, json!(1));
}
