//! Read-side repair while the agent's own open is still waiting for its first commit.

use super::*;

#[tokio::test]
async fn repair_before_pending_open_commits_does_not_overwrite_or_finish_open() {
    let (service, hooks, page, label, _dir) =
        setup_page("pending-open-repair", OLD, OLD_TOKEN).await;
    let accessor = service.page_accessor(&page).unwrap();
    // Page A committed while minimized without reaching the registry; agent then requests C.
    open_url(&service, &page, NEWER, Vec::new()).await;
    let generation = hooks.navigation_generation(&label);
    // Agent reads before C commits; the minimized page still holds A (`NEW`).
    reconcile_with_hooks(
        hooks.as_ref(),
        &label,
        generation,
        &[frame(NEW, true)],
        async { Some(document(NEW, "complete")) },
    )
    .await
    .unwrap();
    let view = service.view(&page).unwrap();
    assert_eq!(view.url.as_deref(), Some(NEWER));
    assert!(view.loading);
    assert!(service.reading_allowed(&page, &accessor, NEW).is_err());

    // Once C's own commit and finish arrive, the pending open still completes.
    let newer_url = Url::parse(NEWER).unwrap();
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeCommitted {
            url: newer_url.clone(),
            document: NEWER_TOKEN.into(),
        },
    ));
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeFinished {
            url: newer_url,
            document: NEWER_TOKEN.into(),
        },
    ));
    let view = service.view(&page).unwrap();
    assert_eq!(view.url.as_deref(), Some(NEWER));
    assert!(!view.loading);
    assert!(service.reading_allowed(&page, &accessor, NEWER).is_ok());
}

#[tokio::test]
async fn admitted_redirect_of_a_pending_open_is_still_repaired_on_the_first_read() {
    let dir = ScratchDir::new("pending-redirect");
    let engine = Arc::new(StubEngine::default());
    let service = PreviewService::new(engine.clone(), PreviewConfig::new(dir.0.join("preview")));
    let page = service.create_web_tab("chat").unwrap();
    open_url(&service, &page, OLD, Vec::new()).await;
    let label = service.page_mount(&page).unwrap().label;
    let hooks = engine.hooks.get().unwrap().clone();
    let accessor = service.page_accessor(&page).unwrap();
    // The engine admitted the requested address and then its redirect target, but no commit
    // callback arrived while the window was minimized.
    assert!(hooks.allow_navigation(&label, &Url::parse(OLD).unwrap()));
    assert!(hooks.allow_navigation(&label, &Url::parse(NEW).unwrap()));
    let generation = hooks.navigation_generation(&label);
    reconcile_with_hooks(
        hooks.as_ref(),
        &label,
        generation,
        &[frame(NEW, true)],
        async { Some(document(NEW, "complete")) },
    )
    .await
    .unwrap();
    let view = service.view(&page).unwrap();
    assert_eq!(view.url.as_deref(), Some(NEW));
    assert!(!view.loading);
    assert!(service.reading_allowed(&page, &accessor, NEW).is_ok());
}
