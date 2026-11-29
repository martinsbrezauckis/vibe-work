//! A cached native retry receipt cannot reopen browser use after its turn has completed.
//! Uses the parent scripted Vibe and a windowless preview engine through `Core::execute`.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use vw_preview::{
    ConsoleEntry, EngineFuture, HistoryStep, MountId, MountSpec, OpenRequest, Placement,
    PreviewEngine, PreviewError, PreviewHooks, Storage,
};

use super::{CHAT, saved_large_4, start};

pub(super) struct Engine;

impl PreviewEngine for Engine {
    fn attach(&self, _: Arc<dyn PreviewHooks>) {}
    fn mount(&self, _: MountSpec) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn navigate(&self, _: &MountId, _: url::Url) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn history(&self, _: &MountId, _: HistoryStep) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn place(&self, _: &MountId, _: Option<Placement>) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn close(&self, _: &MountId) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn screenshot(&self, _: &MountId) -> EngineFuture<'_, Vec<u8>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn drain_console(&self, _: &MountId) -> EngineFuture<'_, Vec<ConsoleEntry>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn wipe(&self, _: &Storage) -> EngineFuture<'_, Vec<PathBuf>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

async fn open(hub: &crate::previews::PreviewHub, page: &str) -> Result<(), PreviewError> {
    hub.service
        .open(OpenRequest {
            session_id: page.to_owned(),
            url: "http://93.184.215.14/".parse().unwrap(),
            allowed_ports: vec![],
            downloads_dir: None,
            wait: false,
            lan: false,
        })
        .await
        .map(|_| ())
}

async fn loaded(name: &str, completed: bool) -> super::Run {
    let run = start(name, &saved_large_4("medium"), "large-4").await;
    let resumed = run
        .core
        .shared
        .gate
        .call(
            "session/resume",
            json!({"sessionId": CHAT, "agentConfig": {"approvalPolicy": "accept-edits"}}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        resumed.result["state"]["session"]["approvalPolicy"]["name"],
        "accept-edits"
    );
    let mut state = resumed.result["state"].clone();
    if completed {
        state["turns"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": "retry-turn", "status": "completed"}));
    }
    let _ = run
        .core
        .shared
        .store
        .load(state, vw_session::LoadKind::New)
        .unwrap();
    run
}

async fn retry(run: &super::Run) {
    let answer = run
        .core
        .execute(
            crate::Origin::Ui,
            crate::Command::Call {
                method: "turn/retry".into(),
                params: json!({
                    "sessionId": CHAT,
                    "expectedTurnId": "failed-turn",
                    "idempotencyKey": "one-click",
                }),
                confirmation_token: None,
            },
        )
        .await
        .unwrap();
    let crate::CommandResult::Reply { result, .. } = answer else {
        panic!("expected a cached retry receipt");
    };
    assert_eq!(result["turn"]["id"], "retry-turn");
}

#[tokio::test]
async fn cached_retry_receipt_releases_browser_protection_without_a_new_turn_event() {
    let run = loaded("retry-browser-cached", true).await;
    let hub = run.core.shared.preview.as_ref().expect("preview fixture");
    hub.service.set_engine_pool("1").await.unwrap();
    let first = hub.service.create_web_tab(CHAT).unwrap();
    open(hub, &first).await.unwrap();
    // The original turn finished and its browser protection was released.
    hub.service.browser_turn_started(CHAT);
    hub.service.browser_turn_observed(CHAT);
    let epoch = hub.service.browser_turn_epoch(CHAT).unwrap();
    assert!(
        hub.service
            .release_browser_for_turn(CHAT, epoch)
            .await
            .unwrap()
    );

    // The fake Vibe returns the original in-progress receipt for the same key, while the store
    // already holds the completed turn. There will be no subsequent turn event to end this call.
    retry(&run).await;
    assert!(
        hub.service.browser_turn_epoch(CHAT).is_some(),
        "a cached receipt must clear the pending browser-turn marker"
    );
    let second = hub.service.create_web_tab("other-chat").unwrap();
    open(hub, &second)
        .await
        .expect("a completed retry must not protect the old browser from another chat");
    assert!(hub.service.page_mount(&first).is_none());
    run.finish().await;
}

#[tokio::test]
async fn a_new_retry_keeps_browser_protected_until_its_turn_is_observed() {
    let run = loaded("retry-browser-active", false).await;
    let hub = run.core.shared.preview.as_ref().expect("preview fixture");
    hub.service.set_engine_pool("1").await.unwrap();
    let first = hub.service.create_web_tab(CHAT).unwrap();
    open(hub, &first).await.unwrap();
    retry(&run).await;
    assert_eq!(hub.service.browser_turn_epoch(CHAT), None);
    let second = hub.service.create_web_tab("other-chat").unwrap();
    assert_eq!(open(hub, &second).await, Err(PreviewError::BrowserBusy));
    run.finish().await;
}

#[tokio::test]
async fn cached_retry_receipt_does_not_resume_stopped_browsers() {
    let run = loaded("retry-browser-stopped", true).await;
    let hub = run.core.shared.preview.as_ref().expect("preview fixture");
    let page = hub.service.create_web_tab(CHAT).unwrap();
    crate::browser::stop_for_chat(&run.core.shared, CHAT);
    assert!(hub.browser.sessions().stopped(CHAT));
    assert!(hub.browser.sessions().stopped(&page));

    retry(&run).await;
    assert!(
        hub.browser.sessions().stopped(CHAT),
        "a cached receipt cannot resume the stopped chat browser"
    );
    assert!(
        hub.browser.sessions().stopped(&page),
        "a cached receipt cannot resume a stopped browser tab"
    );
    run.finish().await;
}

#[tokio::test]
async fn cached_retry_receipt_keeps_a_newer_turn_paused() {
    let run = loaded("retry-browser-newer-paused", true).await;
    let mut state = run.core.shared.store.view(CHAT).unwrap().state.clone();
    state["turns"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "newer-turn", "status": "in_progress"}));
    let _ = run
        .core
        .shared
        .store
        .load(state, vw_session::LoadKind::New)
        .unwrap();
    run.core
        .shared
        .paused_tools
        .pause(CHAT, crate::paused_tools::BROWSER, "Chrome");
    assert!(
        run.core
            .shared
            .paused_tools
            .is_paused(CHAT, crate::paused_tools::BROWSER)
    );

    retry(&run).await;
    assert!(
        run.core
            .shared
            .paused_tools
            .is_paused(CHAT, crate::paused_tools::BROWSER),
        "a cached receipt cannot resume a newer turn's paused tools"
    );
    run.finish().await;
}
