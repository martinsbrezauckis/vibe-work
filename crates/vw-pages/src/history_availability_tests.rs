//! The Project viewer's native history availability reaches each chat's UI view without stale page state.
//! Depends on: the `PreviewEngine` seam and `PagesService`. Called by the service unit test target.
use std::path::PathBuf;
use std::sync::Arc;

use url::Url;
use vw_preview::{
    ConsoleEntry, EngineFuture, HistoryStep, MountId, MountSpec, Placement, PreviewEngine,
    PreviewHooks, Rect, Storage,
};

use super::{PagesConfig, PagesService};
use crate::paths::PagePath;
use crate::viewer::Mount;

struct Engine {
    entered: Option<Arc<tokio::sync::Notify>>,
    release: Option<Arc<tokio::sync::Notify>>,
}

impl PreviewEngine for Engine {
    fn attach(&self, _hooks: Arc<dyn PreviewHooks>) {}
    fn mount(&self, _spec: MountSpec) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn navigate(&self, _id: &MountId, _url: Url) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn history(&self, _id: &MountId, _step: HistoryStep) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn history_availability(&self, id: &MountId) -> EngineFuture<'_, (bool, bool)> {
        let session = id.session_id.clone();
        Box::pin(async move {
            if session == "race" {
                if let Some(entered) = &self.entered {
                    entered.notify_one();
                }
                if let Some(release) = &self.release {
                    release.notified().await;
                }
            }
            Ok((session == "back" || session == "race", session == "forward"))
        })
    }
    fn place(&self, _id: &MountId, _placement: Option<Placement>) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn close(&self, _id: &MountId) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn screenshot(&self, _id: &MountId) -> EngineFuture<'_, Vec<u8>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn drain_console(&self, _id: &MountId) -> EngineFuture<'_, Vec<ConsoleEntry>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn wipe(&self, _storage: &Storage) -> EngineFuture<'_, Vec<PathBuf>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

fn service(engine: Engine) -> PagesService {
    PagesService::new(
        Arc::new(engine),
        PagesConfig::new(PathBuf::from("unused-data"), PathBuf::from("unused-view")),
    )
}

fn show(service: &PagesService, session: &str) {
    let mut state = service.shared.lock();
    state.viewers.entry(session.to_owned()).or_default();
    state.mount = Some(Mount {
        label: format!("vw-preview-pages-{session}"),
        project: PathBuf::new(),
        session: session.to_owned(),
        port: 1234,
        path: None,
        anchor: None,
    });
    state.shown = Some((
        session.to_owned(),
        Rect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        },
    ));
}

#[tokio::test]
async fn history_availability_is_scoped_to_the_mounted_chat() {
    let service = service(Engine {
        entered: None,
        release: None,
    });
    show(&service, "back");
    let back = service.view_with_history("back").await.unwrap();
    assert!(back.can_go_back);
    assert!(!back.can_go_forward);
    show(&service, "forward");
    let forward = service.view_with_history("forward").await.unwrap();
    assert!(!forward.can_go_back);
    assert!(forward.can_go_forward);
    let unmounted = service.view_with_history("back").await.unwrap();
    assert!(!unmounted.can_go_back);
    assert!(!unmounted.can_go_forward);
}

#[tokio::test]
async fn history_read_returns_the_latest_view_after_a_concurrent_navigation() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let service = service(Engine {
        entered: Some(entered.clone()),
        release: Some(release.clone()),
    });
    show(&service, "race");
    let reading = tokio::spawn({
        let service = service.clone();
        async move { service.view_with_history("race").await.unwrap() }
    });
    entered.notified().await;
    service.shared.lock().viewers.get_mut("race").unwrap().path =
        Some(PagePath::parse("after.html").unwrap());
    release.notify_one();
    let view = reading.await.unwrap();
    assert_eq!(view.path.as_deref(), Some("after.html"));
    assert!(
        !view.can_go_back,
        "a changed page must wait for a fresh native history read"
    );
}
