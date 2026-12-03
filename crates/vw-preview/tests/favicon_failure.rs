//! Failed native documents must not start icon requests or lend their refused origin to subrequests.
//! Uses recording native hooks, not page text or a live server; called by the preview crate tests.
#![allow(clippy::unwrap_used)]
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use url::Url;
use vw_preview::{
    ConsoleEntry, EngineError, EngineFuture, HistoryStep, MountId, MountSpec, OpenRequest,
    PageEvent, Placement, PreviewConfig, PreviewEngine, PreviewHooks, PreviewService, Storage,
};

#[derive(Default)]
struct IconEngine {
    hooks: OnceLock<Arc<dyn PreviewHooks>>,
    mounts: Mutex<Vec<MountSpec>>,
    evaluations: std::sync::atomic::AtomicUsize,
}

impl PreviewEngine for IconEngine {
    fn attach(&self, hooks: Arc<dyn PreviewHooks>) {
        assert!(self.hooks.set(hooks).is_ok());
    }
    fn mount(&self, spec: MountSpec) -> EngineFuture<'_, ()> {
        self.mounts.lock().unwrap().push(spec);
        Box::pin(async { Ok(()) })
    }
    fn evaluate_isolated(&self, _: &MountId, _: String) -> EngineFuture<'_, String> {
        self.evaluations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async {
            Ok(serde_json::json!({"url": "http://127.0.0.1:18888/typed-local", "done": true, "data": null}).to_string())
        })
    }
    fn navigate(&self, _: &MountId, _: Url) -> EngineFuture<'_, ()> {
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
        Box::pin(async { Err(EngineError::Unsupported("no pixels".into())) })
    }
    fn drain_console(&self, _: &MountId) -> EngineFuture<'_, Vec<ConsoleEntry>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn wipe(&self, _: &Storage) -> EngineFuture<'_, Vec<PathBuf>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

const ADDRESS: &str = "http://127.0.0.1:18888/typed-local";
const ORIGIN: &str = "http://127.0.0.1:18888";

async fn setup(
    failure: Option<vw_preview::LoadFailure>,
) -> (Arc<IconEngine>, PreviewService, String, String) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(format!("favicon-failure-{}-{next}", std::process::id()));
    let engine = Arc::new(IconEngine::default());
    let service = PreviewService::new(engine.clone(), PreviewConfig::new(root));
    let page = service.create_user_web_tab("chat").unwrap();
    service
        .open(OpenRequest {
            session_id: page.clone(),
            url: ADDRESS.parse().unwrap(),
            allowed_ports: vec![],
            downloads_dir: None,
            wait: false,
            lan: false,
        })
        .await
        .unwrap();
    let label = service.page_mount(&page).unwrap().label;
    let hooks = engine.hooks.get().unwrap();
    assert!(hooks.allow_navigation(&label, &ADDRESS.parse().unwrap()));
    if let Some(failure) = failure {
        service.note_load_failure(std::slice::from_ref(&label), "127.0.0.1", 18888, &failure);
    }
    let document = "0123456789abcdef0123456789abcdef".to_owned();
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeCommitted {
            url: ADDRESS.parse().unwrap(),
            document: document.clone()
        }
    ));
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeFinished {
            url: ADDRESS.parse().unwrap(),
            document
        }
    ));
    assert!(!service.load_state(&page).unwrap().loading);
    (engine, service, page, label)
}

#[tokio::test]
async fn failed_documents_never_evaluate_the_favicon_script() {
    for failure in [
        vw_preview::LoadFailure::Refused("refused by the guard".into()),
        vw_preview::LoadFailure::Network(vw_preview::NetworkFailure::Proxy),
    ] {
        let (engine, service, page, _) = setup(Some(failure)).await;
        assert!(service.load_failure(&page).is_some());
        service.refresh_favicon(&page).await;
        assert_eq!(
            engine.evaluations.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a guard failure document must use the default icon without starting an image request"
        );
    }
}

fn request() -> vw_netguard::LocalRequest<'static> {
    vw_netguard::LocalRequest {
        class: vw_netguard::ip::IpClass::Loopback,
        port: 18888,
        host: "127.0.0.1",
        own_address: false,
        initiator: Some(ORIGIN),
        nested: true,
        tls: false,
    }
}

#[tokio::test]
async fn a_refusal_document_cannot_lend_its_origin_to_an_icon_or_frame() {
    let (_, service, _, label) = setup(Some(vw_preview::LoadFailure::Refused(
        "refused by the guard".into(),
    )))
    .await;
    assert!(matches!(
        service.local_access(&[label], &request()),
        vw_preview::LocalVerdict::Refuse(_)
    ));
}

#[tokio::test]
async fn a_loaded_local_page_keeps_its_icon_and_own_origin_access() {
    let (engine, service, page, label) = setup(None).await;
    service.refresh_favicon(&page).await;
    assert_eq!(
        engine.evaluations.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(
        service.local_access(&[label], &request()),
        vw_preview::LocalVerdict::Allow
    );
}

#[tokio::test]
async fn a_pending_navigation_does_not_restore_the_refusal_documents_subrequest_rights() {
    let (engine, service, page, label) = setup(Some(vw_preview::LoadFailure::Refused(
        "refused by the guard".into(),
    )))
    .await;
    let hooks = engine.hooks.get().unwrap();
    let next: Url = "http://127.0.0.1:18889/healthy".parse().unwrap();
    assert!(hooks.allow_navigation(&label, &next));
    assert_eq!(
        service.load_failure(&page),
        Some(vw_preview::LoadFailure::Loading)
    );
    assert!(matches!(
        service.local_access(std::slice::from_ref(&label), &request()),
        vw_preview::LocalVerdict::Refuse(_)
    ));
    // The person's new top-level navigation retains its ordinary admission.
    let top = vw_netguard::LocalRequest {
        port: 18889,
        initiator: None,
        nested: false,
        ..request()
    };
    assert_eq!(
        service.local_access(&[label], &top),
        vw_preview::LocalVerdict::Allow
    );
}
