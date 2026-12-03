//! Read-side native document reconciliation when the load callback did not update the registry.
//! Runs without a window; native frame delivery and the actual macOS adapter still need GUI proof.

use super::{reconcile, reconcile_with_hooks};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use url::Url;
use vw_preview::{
    ConsoleEntry, EngineError, EngineFuture, FrameAnswer, HistoryStep, MountId, MountSpec,
    OpenRequest, PageEvent, Placement, PreviewConfig, PreviewEngine, PreviewHooks, PreviewService,
    Storage,
};

const OLD: &str = "https://requested.example/";
const NEW: &str = "https://redirected.example/";
const NEWER: &str = "https://newer.example/";
const TOKEN: &str = "11111111111111111111111111111111";
const OLD_TOKEN: &str = "22222222222222222222222222222222";
const NEWER_TOKEN: &str = "33333333333333333333333333333333";
const SAME_NEW_TOKEN: &str = "44444444444444444444444444444444";
const THIRD_TOKEN: &str = "55555555555555555555555555555555";

#[derive(Default)]
struct StubEngine {
    hooks: OnceLock<Arc<dyn PreviewHooks>>,
}

impl PreviewEngine for StubEngine {
    fn attach(&self, hooks: Arc<dyn PreviewHooks>) {
        let _ = self.hooks.set(hooks);
    }
    fn mount(&self, _: MountSpec) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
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

static SCRATCH_SEQ: AtomicUsize = AtomicUsize::new(0);

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(name: &str) -> Self {
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("vw-reconcile-{name}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn open_url(service: &PreviewService, session_id: &str, url: &str, allowed_ports: Vec<u16>) {
    service
        .open(OpenRequest {
            session_id: session_id.to_owned(),
            url: Url::parse(url).unwrap(),
            allowed_ports,
            downloads_dir: None,
            wait: false,
            lan: false,
        })
        .await
        .unwrap();
}

async fn setup_page(
    name: &str,
    url: &str,
    token: &str,
) -> (
    PreviewService,
    Arc<dyn PreviewHooks>,
    String,
    String,
    ScratchDir,
) {
    let dir = ScratchDir::new(name);
    let engine = Arc::new(StubEngine::default());
    let mut config = PreviewConfig::new(dir.0.join(name));
    // The two-page cases need both mounts resident at the same time.
    config.memory_probe = Some(Arc::new(|| (Some(8), Some(2048))));
    let service = PreviewService::new(engine.clone(), config);
    let page = service.create_web_tab("chat").unwrap();
    open_url(&service, &page, url, Vec::new()).await;
    let label = service.page_mount(&page).unwrap().label;
    let hooks = engine.hooks.get().unwrap().clone();
    let parsed = Url::parse(url).unwrap();
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeCommitted {
            url: parsed.clone(),
            document: token.into(),
        },
    ));
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeFinished {
            url: parsed,
            document: token.into(),
        },
    ));
    (service, hooks, page, label, dir)
}

fn frame(url: &str, main: bool) -> FrameAnswer {
    FrameAnswer {
        id: "1".into(),
        generation: Some(1),
        main,
        url: url.into(),
        origin: None,
        value: "null".into(),
    }
}

fn document(url: &str, state: &str) -> String {
    serde_json::json!([url, "Redirected title", state, TOKEN]).to_string()
}

#[tokio::test]
async fn missing_commit_callback_is_repaired_before_the_first_read_returns() {
    let mut events = Vec::new();
    reconcile(
        Some(Url::parse(OLD).unwrap()),
        &[frame(NEW, true)],
        async { Some(document(NEW, "complete")) },
        |batch| {
            events.extend(batch);
            Some(true)
        },
    )
    .await
    .unwrap();
    assert_eq!(
        events,
        vec![
            PageEvent::NativeCommitted {
                url: Url::parse(NEW).unwrap(),
                document: TOKEN.into(),
            },
            PageEvent::TitleAt {
                url: Url::parse(NEW).unwrap(),
                text: "Redirected title".into(),
            },
            PageEvent::NativeFinished {
                url: Url::parse(NEW).unwrap(),
                document: TOKEN.into(),
            },
        ]
    );
}

#[tokio::test]
async fn an_unfinished_document_commits_without_claiming_a_finished_load() {
    let mut events = Vec::new();
    reconcile(
        None,
        &[frame(NEW, true)],
        async { Some(document(NEW, "loading")) },
        |batch| {
            events.extend(batch);
            Some(true)
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        events.first(),
        Some(PageEvent::NativeCommitted { .. })
    ));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, PageEvent::NativeFinished { .. }))
    );
}

#[tokio::test]
async fn unchanged_or_unproven_main_frame_does_not_poll_another_script() {
    for frames in [
        vec![],
        vec![frame(NEW, false)],
        vec![frame(NEW, true), frame(NEW, true)],
        vec![frame("", true)],
        vec![frame("about:blank", true)],
        vec![frame(OLD, true)],
        vec![frame("https://requested.example/changed#fragment", true)],
    ] {
        let polled = AtomicBool::new(false);
        let mut events = Vec::new();
        reconcile(
            Some(Url::parse(OLD).unwrap()),
            &frames,
            async {
                polled.store(true, Ordering::Relaxed);
                Some(document(NEW, "complete"))
            },
            |batch| {
                events.extend(batch);
                Some(true)
            },
        )
        .await
        .unwrap();
        assert!(!polled.load(Ordering::Relaxed));
        assert_eq!(events, []);
    }
}

#[tokio::test]
async fn missing_invalid_or_racing_document_never_changes_the_registry() {
    for json in [
        None,
        Some(String::new()),
        Some("not json".into()),
        Some(document(OLD, "complete")),
        Some(serde_json::json!([NEW, "title", "complete", "bad-token"]).to_string()),
    ] {
        let mut events = Vec::new();
        reconcile(
            Some(Url::parse(OLD).unwrap()),
            &[frame(NEW, true)],
            async { json },
            |batch| {
                events.extend(batch);
                Some(true)
            },
        )
        .await
        .unwrap();
        assert_eq!(events, []);
    }
}

#[tokio::test]
async fn policy_rejection_stops_before_title_or_finish() {
    let dir = ScratchDir::new("policy-refusal");
    let engine = Arc::new(StubEngine::default());
    let service = PreviewService::new(engine.clone(), PreviewConfig::new(dir.0.join("preview")));
    open_url(
        &service,
        "app-policy",
        "http://127.0.0.1:41000/",
        vec![41000],
    )
    .await;
    let label = service.page_mount("app-policy").unwrap().label;
    let hooks = engine.hooks.get().unwrap().clone();
    let generation = hooks.navigation_generation(&label);
    let forbidden = "http://127.0.0.1:41001/";
    let result = reconcile_with_hooks(
        hooks.as_ref(),
        &label,
        generation,
        &[frame(forbidden, true)],
        async { Some(document(forbidden, "complete")) },
    )
    .await;
    assert!(result.is_err());
    let view = service.view("app-policy").unwrap();
    assert_eq!(view.url.as_deref(), Some("http://127.0.0.1:41000/"));
    assert_eq!(view.title, None);
    assert!(!view.loading);
    assert_eq!(view.refused, vec![forbidden]);
}

#[tokio::test]
async fn newer_commit_before_reconcile_apply_wins_and_rejects_stale_read() {
    let (service, hooks, page, label, _dir) = setup_page("newer-commit", OLD, OLD_TOKEN).await;
    let accessor = service.page_accessor(&page).unwrap();
    let generation = hooks.navigation_generation(&label);
    let newer = Url::parse(NEWER).unwrap();
    reconcile_with_hooks(
        hooks.as_ref(),
        &label,
        generation,
        &[frame(NEW, true)],
        async {
            assert!(hooks.page_event(
                &label,
                PageEvent::NativeCommitted {
                    url: newer.clone(),
                    document: NEWER_TOKEN.into(),
                },
            ));
            assert!(hooks.page_event(
                &label,
                PageEvent::NativeFinished {
                    url: newer.clone(),
                    document: NEWER_TOKEN.into(),
                },
            ));
            Some(document(NEW, "complete"))
        },
    )
    .await
    .unwrap();
    let view = service.view(&page).unwrap();
    assert_eq!(view.url.as_deref(), Some(NEWER));
    assert!(!view.loading);
    assert!(service.reading_allowed(&page, &accessor, NEW).is_err());
}

#[tokio::test]
async fn newer_commit_with_same_url_as_stored_or_observed_wins() {
    let (service, hooks, page, label, _dir) = setup_page("same-url-stored", OLD, OLD_TOKEN).await;
    let accessor = service.page_accessor(&page).unwrap();
    let generation = hooks.navigation_generation(&label);
    let old_url = Url::parse(OLD).unwrap();
    reconcile_with_hooks(
        hooks.as_ref(),
        &label,
        generation,
        &[frame(NEW, true)],
        async {
            assert!(hooks.page_event(
                &label,
                PageEvent::NativeCommitted {
                    url: old_url.clone(),
                    document: NEWER_TOKEN.into(),
                },
            ));
            assert!(hooks.page_event(
                &label,
                PageEvent::NativeFinished {
                    url: old_url.clone(),
                    document: NEWER_TOKEN.into(),
                },
            ));
            Some(document(NEW, "complete"))
        },
    )
    .await
    .unwrap();
    assert_eq!(service.view(&page).unwrap().url.as_deref(), Some(OLD));
    assert!(service.reading_allowed(&page, &accessor, NEW).is_err());

    // Same URL as the missed page A but a newer document token: A must not replace B's token.
    let generation = hooks.navigation_generation(&label);
    let new_url = Url::parse(NEW).unwrap();
    reconcile_with_hooks(
        hooks.as_ref(),
        &label,
        generation,
        &[frame(NEW, true)],
        async {
            assert!(hooks.page_event(
                &label,
                PageEvent::NativeCommitted {
                    url: new_url.clone(),
                    document: SAME_NEW_TOKEN.into(),
                },
            ));
            Some(document(NEW, "loading"))
        },
    )
    .await
    .unwrap();
    assert!(service.view(&page).unwrap().loading);
    // An older token finish is ignored while the newer document's finish completes it.
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeFinished {
            url: new_url.clone(),
            document: TOKEN.into(),
        },
    ));
    assert!(service.view(&page).unwrap().loading);
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeFinished {
            url: new_url,
            document: SAME_NEW_TOKEN.into(),
        },
    ));
    assert!(!service.view(&page).unwrap().loading);
}

#[tokio::test]
async fn navigation_started_during_read_or_before_reconcile_blocks_repair() {
    let (service, hooks, page, label, _dir) = setup_page("nav-started", OLD, OLD_TOKEN).await;
    let accessor = service.page_accessor(&page).unwrap();
    let generation = hooks.navigation_generation(&label);
    let newer = Url::parse(NEWER).unwrap();
    reconcile_with_hooks(
        hooks.as_ref(),
        &label,
        generation,
        &[frame(NEW, true)],
        async {
            assert!(hooks.allow_navigation(&label, &newer));
            Some(document(NEW, "complete"))
        },
    )
    .await
    .unwrap();
    assert_eq!(service.view(&page).unwrap().url.as_deref(), Some(OLD));
    assert!(service.reading_allowed(&page, &accessor, NEW).is_err());

    // A navigation recorded between read start and reconcile does not even poll the second script.
    let generation = hooks.navigation_generation(&label);
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeCommitted {
            url: newer.clone(),
            document: NEWER_TOKEN.into(),
        },
    ));
    let polled = AtomicBool::new(false);
    reconcile_with_hooks(
        hooks.as_ref(),
        &label,
        generation,
        &[frame("https://third.example/", true)],
        async {
            polled.store(true, Ordering::Relaxed);
            Some(document("https://third.example/", "complete"))
        },
    )
    .await
    .unwrap();
    assert!(!polled.load(Ordering::Relaxed));
    assert_eq!(service.view(&page).unwrap().url.as_deref(), Some(NEWER));
}

#[tokio::test]
async fn second_chat_commit_and_benign_same_document_commit_keep_working() {
    let (service, hooks, page, label, _dir) = setup_page("two-chats", OLD, OLD_TOKEN).await;
    let other_page = service.create_web_tab("other").unwrap();
    open_url(&service, &other_page, OLD, Vec::new()).await;
    let other_label = service.page_mount(&other_page).unwrap().label;
    let generation = hooks.navigation_generation(&label);
    let newer = Url::parse(NEWER).unwrap();
    reconcile_with_hooks(
        hooks.as_ref(),
        &label,
        generation,
        &[frame(NEW, true)],
        async {
            assert!(hooks.page_event(
                &other_label,
                PageEvent::NativeCommitted {
                    url: newer.clone(),
                    document: NEWER_TOKEN.into(),
                },
            ));
            Some(document(NEW, "complete"))
        },
    )
    .await
    .unwrap();
    assert_eq!(service.view(&page).unwrap().url.as_deref(), Some(NEW));
    assert_eq!(
        service.view(&other_page).unwrap().url.as_deref(),
        Some(NEWER)
    );

    // If the same page's real callback arrives concurrently while reconciling, the read stays valid.
    let accessor = service.page_accessor(&page).unwrap();
    let generation = hooks.navigation_generation(&label);
    let third = "https://third.example/";
    let third_url = Url::parse(third).unwrap();
    reconcile_with_hooks(
        hooks.as_ref(),
        &label,
        generation,
        &[frame(third, true)],
        async {
            assert!(hooks.page_event(
                &label,
                PageEvent::NativeCommitted {
                    url: third_url.clone(),
                    document: THIRD_TOKEN.into(),
                },
            ));
            assert!(hooks.page_event(
                &label,
                PageEvent::NativeFinished {
                    url: third_url.clone(),
                    document: THIRD_TOKEN.into(),
                },
            ));
            Some(serde_json::json!([third, "Third title", "complete", THIRD_TOKEN]).to_string())
        },
    )
    .await
    .unwrap();
    assert_eq!(service.view(&page).unwrap().url.as_deref(), Some(third));
    assert!(service.reading_allowed(&page, &accessor, third).is_ok());

    // Closing the mount before apply leaves the closed mount alone.
    let generation = hooks.navigation_generation(&label);
    service.close(&page).await.unwrap();
    assert_eq!(
        hooks.page_events_at_generation(&label, generation.unwrap(), vec![]),
        None
    );
}

async fn open_committed(
    service: &PreviewService,
    hooks: &dyn PreviewHooks,
    session_id: &str,
    url: &str,
    token: &str,
    allowed_ports: Vec<u16>,
) -> String {
    let parsed = Url::parse(url).unwrap();
    open_url(service, session_id, url, allowed_ports).await;
    let label = service.page_mount(session_id).unwrap().label;
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeCommitted {
            url: parsed.clone(),
            document: token.into(),
        },
    ));
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeFinished {
            url: parsed,
            document: token.into(),
        },
    ));
    label
}

#[tokio::test]
async fn eviction_and_remount_during_read_are_rejected() {
    let dir = ScratchDir::new("evict-remount");
    let engine = Arc::new(StubEngine::default());
    let mut config = PreviewConfig::new(dir.0.join("evict-remount"));
    config.live_cap = 1;
    let service = PreviewService::new(engine.clone(), config);
    service.set_engine_pool("1").await.unwrap();
    let page = service.create_web_tab("chat").unwrap();
    open_url(&service, &page, OLD, vec![]).await;
    let hooks = engine.hooks.get().unwrap().clone();
    let label1 = open_committed(&service, hooks.as_ref(), &page, OLD, OLD_TOKEN, vec![]).await;
    let accessor = service.page_accessor(&page).unwrap();
    let gen1 = hooks.navigation_generation(&label1);
    let other = service.create_web_tab("other").unwrap();
    // Eviction between read start and repair leaves the page at `OLD`.
    reconcile_with_hooks(hooks.as_ref(), &label1, gen1, &[frame(NEW, true)], async {
        open_url(&service, &other, NEWER, vec![]).await;
        assert!(service.page_mount(&page).is_none());
        Some(document(NEW, "complete"))
    })
    .await
    .unwrap();
    assert_eq!(service.view(&page).unwrap().url.as_deref(), Some(OLD));
    assert!(service.reading_allowed(&page, &accessor, NEW).is_err());

    // Remount onto a new label between read start and repair also rejects the stale label.
    let label2 = open_committed(&service, hooks.as_ref(), &page, OLD, THIRD_TOKEN, vec![]).await;
    assert_ne!(label2, label1);
    let gen2 = hooks.navigation_generation(&label2);
    reconcile_with_hooks(hooks.as_ref(), &label2, gen2, &[frame(NEW, true)], async {
        open_url(&service, &other, NEWER, vec![]).await;
        let label3 = open_committed(
            &service,
            hooks.as_ref(),
            &page,
            OLD,
            "66666666666666666666666666666666",
            vec![],
        )
        .await;
        assert_ne!(label3, label2);
        Some(document(NEW, "complete"))
    })
    .await
    .unwrap();
    assert_eq!(service.view(&page).unwrap().url.as_deref(), Some(OLD));
    assert!(service.reading_allowed(&page, &accessor, NEW).is_err());
}

#[tokio::test]
async fn two_mounts_reconciling_concurrently_apply_independently() {
    let (service, hooks, page_a, label_a, _dir) =
        setup_page("concurrent-two", OLD, OLD_TOKEN).await;
    let page_b = service.create_web_tab("second").unwrap();
    let label_b = open_committed(
        &service,
        hooks.as_ref(),
        &page_b,
        OLD,
        SAME_NEW_TOKEN,
        vec![],
    )
    .await;
    let (acc_a, acc_b) = (
        service.page_accessor(&page_a).unwrap(),
        service.page_accessor(&page_b).unwrap(),
    );
    let (gen_a, gen_b) = (
        hooks.navigation_generation(&label_a),
        hooks.navigation_generation(&label_b),
    );
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let (barrier_a, barrier_b) = (Arc::clone(&barrier), Arc::clone(&barrier));
    let doc_b = serde_json::json!([NEWER, "B title", "complete", NEWER_TOKEN]).to_string();
    let (frames_a, frames_b) = ([frame(NEW, true)], [frame(NEWER, true)]);
    let (res_a, res_b) = tokio::join!(
        reconcile_with_hooks(hooks.as_ref(), &label_a, gen_a, &frames_a, async move {
            barrier_a.wait().await;
            Some(document(NEW, "complete"))
        }),
        reconcile_with_hooks(hooks.as_ref(), &label_b, gen_b, &frames_b, async move {
            barrier_b.wait().await;
            Some(doc_b)
        }),
    );
    res_a.unwrap();
    res_b.unwrap();
    assert_eq!(service.view(&page_a).unwrap().url.as_deref(), Some(NEW));
    assert_eq!(service.view(&page_b).unwrap().url.as_deref(), Some(NEWER));
    assert!(service.reading_allowed(&page_a, &acc_a, NEW).is_ok());
    assert!(service.reading_allowed(&page_a, &acc_a, NEWER).is_err());
    assert!(service.reading_allowed(&page_b, &acc_b, NEWER).is_ok());
    assert!(service.reading_allowed(&page_b, &acc_b, NEW).is_err());
}

#[tokio::test]
async fn refused_navigation_attempt_during_read_blocks_repair() {
    let dir = ScratchDir::new("refused-during-read");
    let engine = Arc::new(StubEngine::default());
    let service = PreviewService::new(engine.clone(), PreviewConfig::new(dir.0.join("preview")));
    let (allowed, next_allowed, forbidden) = (
        "http://127.0.0.1:41000/",
        "http://127.0.0.1:41002/",
        "http://127.0.0.1:41001/",
    );
    let page = "app-refused-nav";
    // Mount & commit initial allowed origin before testing a refused navigation during a read.
    let hooks_cell = &engine.hooks;
    open_url(&service, page, allowed, vec![41000, 41002]).await;
    let hooks = hooks_cell.get().unwrap().clone();
    let label = open_committed(
        &service,
        hooks.as_ref(),
        page,
        allowed,
        OLD_TOKEN,
        vec![41000, 41002],
    )
    .await;
    let accessor = service.page_accessor(page).unwrap();
    let generation = hooks.navigation_generation(&label);
    let next_doc =
        serde_json::json!([next_allowed, "Next", "complete", SAME_NEW_TOKEN]).to_string();
    reconcile_with_hooks(
        hooks.as_ref(),
        &label,
        generation,
        &[frame(next_allowed, true)],
        async {
            assert!(!hooks.allow_navigation(&label, &Url::parse(forbidden).unwrap()));
            Some(next_doc)
        },
    )
    .await
    .unwrap();
    let view = service.view(page).unwrap();
    assert_eq!(view.url.as_deref(), Some(allowed));
    assert_eq!(view.refused, vec![forbidden]);
    assert!(
        service
            .reading_allowed(page, &accessor, next_allowed)
            .is_err()
    );
}

#[tokio::test]
async fn evaluate_main_and_reconcile_captures_generation_before_evaluate() {
    let (service, hooks, page, label, _dir) = setup_page("eval-order", OLD, OLD_TOKEN).await;
    let accessor = service.page_accessor(&page).unwrap();
    let hooks_in_eval = Arc::clone(&hooks);
    let label_in_eval = label.clone();
    super::super::evaluate_main_and_reconcile(
        Some(hooks),
        &label,
        async move {
            assert!(hooks_in_eval.page_event(
                &label_in_eval,
                PageEvent::NativeCommitted {
                    url: Url::parse(NEWER).unwrap(),
                    document: NEWER_TOKEN.into(),
                },
            ));
            Ok(vec![frame(NEW, true)])
        },
        |hooks, generation, answers| {
            let label = label.clone();
            async move {
                reconcile_with_hooks(hooks.as_ref(), &label, generation, &answers, async {
                    Some(document(NEW, "complete"))
                })
                .await?;
                Ok(answers)
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(service.view(&page).unwrap().url.as_deref(), Some(NEWER));
    assert!(service.reading_allowed(&page, &accessor, NEW).is_err());
}

#[path = "native_document_pending_open_tests.rs"]
mod pending_open;
