//! Stop during the off-thread starting-rule capture must prevent a later host dispatch.
#![cfg(feature = "e2e-script")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use support::{Rig, SESSION};
use vw_browser::Actor;

struct NoNavigation;
impl vw_browser::Navigate for NoNavigation {
    fn open<'a>(&'a self, _: &'a str, _: &'a str) -> vw_browser::NavFuture<'a> {
        Box::pin(async { Err("unexpected navigation".into()) })
    }
}

struct HeldCapture {
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}
impl vw_browser::delegation::DelegationAuthorizer for HeldCapture {
    fn pending_rule_check(&self, _: &str) -> Option<vw_browser::delegation::PendingRuleCheck> {
        self.entered.send(()).unwrap();
        self.release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(20))
            .unwrap();
        None
    }
}

async fn stop_while_rule_capture_waits(resume: bool) {
    let rig = Rig::new().await;
    rig.service
        .rebind_handoff_downloads(SESSION, Some(&rig.dir));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    rig.browser.set_delegation_authorizer(Arc::new(HeldCapture {
        entered: entered_tx,
        release: Mutex::new(release_rx),
    }));
    let browser = rig.browser.clone();
    let work = tokio::spawn(async move {
        let action = vw_browser::parse(&serde_json::json!({
            "action":"files.download", "url":"https://93.184.215.14/file.txt"
        }))
        .unwrap();
        browser
            .act(SESSION, action, Actor::Agent, &NoNavigation)
            .await
    });
    tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(10)).unwrap())
        .await
        .unwrap();
    rig.browser.sessions().stop(SESSION);
    if resume {
        rig.browser.sessions().resume(SESSION);
    }
    release_tx.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(10), work)
        .await
        .unwrap()
        .unwrap();
    assert!(
        result
            .as_ref()
            .is_err_and(|error| error.outcome == vw_browser::Outcome::Stopped),
        "{result:?}"
    );
    assert!(
        rig.service.chat_downloads(SESSION).is_empty(),
        "download must never reach host dispatch"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_during_rule_capture_cannot_dispatch_download() {
    stop_while_rule_capture_waits(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_then_resume_during_rule_capture_still_cancels_old_act() {
    stop_while_rule_capture_waits(true).await;
}
