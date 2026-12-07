//! An explicit reload is a tracked pending open, so a certificate failure on reload can be attributed.
//! Uses a recording engine and explicit lifecycle callbacks; no browser, network request or wall-clock wait.
//! PREDICT: before this change `history(Reload)` never called `begin_open`, so `main_load_uncommitted` was `None` and the failure was dropped.
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use url::Url;
use vw_preview::{
    ConsoleEntry, EngineError, EngineFuture, HistoryStep, MountId, MountSpec, OpenRequest,
    PageEvent, Placement, PreviewConfig, PreviewEngine, PreviewError, PreviewHooks, PreviewService,
    Storage,
};

#[derive(Default)]
struct DeferredEngine {
    hooks: OnceLock<Arc<dyn PreviewHooks>>,
    mounts: Mutex<Vec<MountSpec>>,
    /// While set, the engine refuses every history step (a reload it never starts).
    refuse_history: AtomicBool,
}

impl DeferredEngine {
    fn finish(&self, spec: &MountSpec) {
        let hooks = self.hooks.get().unwrap();
        assert!(hooks.page_event(&spec.id.label, PageEvent::Started(spec.url.clone())));
        assert!(hooks.page_event(&spec.id.label, PageEvent::Finished(spec.url.clone())));
    }
}

impl PreviewEngine for DeferredEngine {
    fn attach(&self, hooks: Arc<dyn PreviewHooks>) {
        assert!(self.hooks.set(hooks).is_ok());
    }
    fn mount(&self, spec: MountSpec) -> EngineFuture<'_, ()> {
        self.mounts.lock().unwrap().push(spec);
        Box::pin(async { Ok(()) })
    }
    fn navigate(&self, _: &MountId, _: Url) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn history(&self, _: &MountId, _: HistoryStep) -> EngineFuture<'_, ()> {
        let refuse = self.refuse_history.load(Ordering::SeqCst);
        Box::pin(async move {
            if refuse {
                Err(EngineError::Platform(
                    "the engine refused the reload".into(),
                ))
            } else {
                Ok(())
            }
        })
    }
    fn place(&self, _: &MountId, _: Option<Placement>) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn close(&self, _: &MountId) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn screenshot(&self, _: &MountId) -> EngineFuture<'_, Vec<u8>> {
        Box::pin(async { Err(EngineError::Unsupported("no pixels".into())) })
    }
    fn drain_console(&self, _: &MountId) -> EngineFuture<'_, Vec<ConsoleEntry>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn wipe(&self, _: &Storage) -> EngineFuture<'_, Vec<PathBuf>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

fn request(session: &str) -> OpenRequest {
    OpenRequest {
        session_id: session.into(),
        url: "https://93.184.215.14/".parse().unwrap(),
        allowed_ports: Vec::new(),
        downloads_dir: None,
        wait: false,
        lan: false,
    }
}

#[tokio::test]
async fn an_explicit_reload_is_a_tracked_pending_open_with_a_new_token() {
    let engine = Arc::new(DeferredEngine::default());
    let config = PreviewConfig::new(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".scratch/reload-pending"),
    );
    let service = PreviewService::new(engine.clone(), config);
    service.set_engine_pool("1").await.unwrap();
    service.open(request("page")).await.unwrap();
    let spec = engine.mounts.lock().unwrap().last().unwrap().clone();
    let label = spec.id.label.clone();
    let hooks = engine.hooks.get().unwrap().clone();
    let (_, first) = hooks.main_load_uncommitted(&label).unwrap();
    engine.finish(&spec);
    assert!(
        hooks.main_load_uncommitted(&label).is_none(),
        "committed page"
    );
    for step in [HistoryStep::Reload, HistoryStep::ReloadBypassCache] {
        service.history("page", step).await.unwrap();
        let (url, token) = hooks
            .main_load_uncommitted(&label)
            .expect("a reload is a pending, uncommitted main load");
        assert_eq!(url, spec.url);
        assert_ne!(token, first, "a reload takes a new open token");
        assert!(service.load_state("page").unwrap().loading);
        // The refusal of the reloaded document's certificate ends that load, once, with its row.
        let mut rows = 0;
        assert!(hooks.main_load_failed_for(&label, Some(token), &mut || rows += 1));
        assert_eq!(rows, 1);
        assert!(!service.load_state("page").unwrap().loading);
        assert!(!hooks.main_load_failed_for(&label, Some(token), &mut || rows += 1));
        assert_eq!(rows, 1);
        // Reset for the next step: the page loads again.
        service.open(request("page")).await.unwrap();
        engine.finish(&spec);
    }
}

const DOCUMENT: &str = "0123456789abcdef0123456789abcdef";

/// A loaded page of session `page`, ready for reloads.
struct Rig {
    engine: Arc<DeferredEngine>,
    service: PreviewService,
    spec: MountSpec,
    hooks: Arc<dyn PreviewHooks>,
}

impl Rig {
    async fn loaded(scratch: &str) -> Self {
        let engine = Arc::new(DeferredEngine::default());
        let config = PreviewConfig::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(".scratch")
                .join(scratch),
        );
        let service = PreviewService::new(engine.clone(), config);
        service.set_engine_pool("1").await.unwrap();
        service.open(request("page")).await.unwrap();
        let spec = engine.mounts.lock().unwrap().last().unwrap().clone();
        let hooks = engine.hooks.get().unwrap().clone();
        engine.finish(&spec);
        Self {
            engine,
            service,
            spec,
            hooks,
        }
    }

    fn label(&self) -> &str {
        &self.spec.id.label
    }

    /// The page read check the agent's reads pass: the page's own address, as the engine reports it.
    fn read(&self) -> Result<(), PreviewError> {
        let accessor = self.service.page_accessor("page").unwrap();
        self.service
            .reading_allowed_typed("page", &accessor, self.spec.url.as_str())
    }

    /// A reload the engine accepts whose server certificate is then refused: the load ends as a failed one.
    async fn failed_reload(&self) {
        self.service
            .history("page", HistoryStep::Reload)
            .await
            .unwrap();
        let (_, token) = self.hooks.main_load_uncommitted(self.label()).unwrap();
        assert!(
            self.hooks
                .main_load_failed_for(self.label(), Some(token), &mut || {})
        );
        assert_eq!(self.read(), Err(PreviewError::ErrorPageRead));
    }
}

/// A reload used to clear the failed-page guard before any new document
/// committed, so the previous same-origin document the webview still shows became readable again.
#[tokio::test]
async fn a_reload_after_a_failed_load_keeps_the_failed_page_guard_until_a_document_commits() {
    let rig = Rig::loaded("reload-guard").await;
    assert_eq!(rig.read(), Ok(()), "a committed page reads");
    rig.failed_reload().await;
    // Reloaded again: the engine took it, nothing has started or committed.
    rig.service
        .history("page", HistoryStep::Reload)
        .await
        .unwrap();
    assert_eq!(
        rig.read(),
        Err(PreviewError::ErrorPageRead),
        "the old document stays unreadable while the reload has not committed"
    );
    // The same holds for the other reload step.
    rig.service
        .history("page", HistoryStep::ReloadBypassCache)
        .await
        .unwrap();
    assert_eq!(rig.read(), Err(PreviewError::ErrorPageRead));
    // A new native main document commits: the failure no longer describes what is on screen.
    assert!(rig.hooks.page_event(
        rig.label(),
        PageEvent::NativeCommitted {
            url: rig.spec.url.clone(),
            document: DOCUMENT.into(),
        }
    ));
    assert_eq!(rig.read(), Ok(()), "the committed reload reads again");
}

/// The reload that fails again keeps the guard too (the guard is set once more by the failure of that load).
#[tokio::test]
async fn a_reload_that_fails_again_ends_as_a_failed_load_with_the_guard_set() {
    let rig = Rig::loaded("reload-fails-again").await;
    rig.failed_reload().await;
    rig.failed_reload().await;
    assert!(!rig.service.load_state("page").unwrap().loading);
}

/// Engine error: the failed-page guard is still there when the engine refused the reload.
/// The refused reload is not a pending, uncommitted main load that a later certificate challenge for
/// the same server could be attributed to.
#[tokio::test]
async fn a_reload_the_engine_refuses_keeps_the_guard_and_leaves_no_pending_load() {
    let rig = Rig::loaded("reload-refused-after-failure").await;
    rig.failed_reload().await;
    rig.engine.refuse_history.store(true, Ordering::SeqCst);
    assert!(
        rig.service
            .history("page", HistoryStep::Reload)
            .await
            .is_err(),
        "the engine's refusal reaches the caller"
    );
    assert_eq!(
        rig.read(),
        Err(PreviewError::ErrorPageRead),
        "the refused reload did not clear the failed-page guard"
    );
    assert_eq!(
        rig.hooks.main_load_uncommitted(rig.label()),
        None,
        "a refused reload leaves no uncommitted main load"
    );
    assert!(!rig.service.load_state("page").unwrap().loading);
    let mut rows = 0;
    assert!(
        !rig.hooks
            .main_load_failed_for(rig.label(), None, &mut || rows += 1),
        "no load runs, so a failure the engine reports changes nothing"
    );
    assert_eq!(rows, 0, "and writes no failed row");
}

/// A refused reload of a page that never failed leaves the page as it was.
#[tokio::test]
async fn a_reload_the_engine_refuses_leaves_a_good_page_as_it_was() {
    let rig = Rig::loaded("reload-refused-good").await;
    rig.engine.refuse_history.store(true, Ordering::SeqCst);
    assert!(
        rig.service
            .history("page", HistoryStep::ReloadBypassCache)
            .await
            .is_err()
    );
    assert_eq!(rig.hooks.main_load_uncommitted(rig.label()), None);
    assert!(!rig.service.load_state("page").unwrap().loading);
    assert_eq!(rig.read(), Ok(()));
}

/// A refused reload does not take away the open that was still loading when it was asked for.
#[tokio::test]
async fn a_reload_the_engine_refuses_keeps_the_open_that_was_still_loading() {
    let rig = Rig::loaded("reload-refused-open").await;
    rig.service.open(request("page")).await.unwrap();
    let (url, _) = rig.hooks.main_load_uncommitted(rig.label()).unwrap();
    rig.engine.refuse_history.store(true, Ordering::SeqCst);
    assert!(
        rig.service
            .history("page", HistoryStep::Reload)
            .await
            .is_err()
    );
    let (still, _) = rig
        .hooks
        .main_load_uncommitted(rig.label())
        .expect("the earlier open is still the pending load");
    assert_eq!(still, url);
    assert!(rig.service.load_state("page").unwrap().loading);
}
