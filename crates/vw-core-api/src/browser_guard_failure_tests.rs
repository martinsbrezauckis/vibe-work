//! The guard's typed failure reaches the page that asked, and only as the failure of its main document.
//! Depends on the proxy fixture in `browser_capture_proxy_tests`; called by its unit-test module.

use super::*;
use crate::browser_guard::load_failure;
use vw_netguard::GuardFailure;
use vw_preview::{LoadFailure, NetworkFailure};

/// What the page behind `label` gets for a plain request to `target`, sent through its store's listener.
async fn through_guard(guard: &NetGuard, label: &str, target: &str) -> String {
    let proxy = reqwest::Proxy::all(guard.proxy_url_for_store("web", label).unwrap()).unwrap();
    reqwest::Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
        .get(target)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
}

/// The engine admits a navigation to `url`, the guard serves `request`, and the engine commits and finishes the
/// document. The page's failure then, as the service knows it.
async fn failure_after(
    name: &str,
    proxy: &str,
    request: &str,
    document: &str,
) -> (Option<LoadFailure>, String) {
    let (core, guard, _fetch, engine) = fixture(name, document, None).await;
    guard.set_upstream(Upstream::from_values(Some(proxy), None, None, None));
    let service = core.shared.preview.as_ref().unwrap().service.clone();
    let label = engine
        .mounted
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .label
        .clone();
    let hooks = engine.hooks.lock().unwrap().as_ref().unwrap().clone();
    let url: url::Url = document.parse().unwrap();
    assert!(hooks.allow_navigation(&label, &url));
    let body = through_guard(&guard, &label, request).await;
    let token = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned();
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeCommitted {
            url: url.clone(),
            document: token.clone(),
        }
    ));
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeFinished {
            url,
            document: token
        }
    ));
    let failure = service.load_failure("capture-page");
    core.shutdown().await;
    (failure, body)
}

async fn closed_proxy() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{address}")
}

#[tokio::test]
async fn late_public_head_cannot_turn_mixed_commit_into_private_media_grant() {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    let page = "http://allowed.test/";
    let (core, guard, _fetch, engine) = fixture("mixed-before-head", page, None).await;
    guard.set_upstream(Upstream::from_values(
        Some(&format!("http://{address}")),
        None,
        None,
        None,
    ));
    let service = core.shared.preview.as_ref().unwrap().service.clone();
    let label = service.page_mount("capture-page").unwrap().label;
    service.record_connected_addresses(
        &label,
        "allowed.test",
        80,
        &["10.20.30.40:80".parse().unwrap()],
    );
    let hooks = engine.hooks.lock().unwrap().as_ref().unwrap().clone();
    let url: url::Url = page.parse().unwrap();
    assert!(hooks.allow_navigation(&label, &url));
    let request_guard = guard.clone();
    let request_label = label.clone();
    let task =
        tokio::spawn(async move { through_guard(&request_guard, &request_label, page).await });
    let (mut upstream, _) = proxy.accept().await.unwrap();
    let _ = head(&mut upstream).await;
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeCommitted {
            url,
            document: "dddddddddddddddddddddddddddddddd".into()
        }
    ));
    let media: url::Url = "http://10.20.30.40/media".parse().unwrap();
    let before = service.lan_media_addresses("capture-page", &media).await;
    upstream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
        .await
        .unwrap();
    drop(upstream);
    task.await.unwrap();
    let after = service.lan_media_addresses("capture-page", &media).await;
    assert!(
        before.is_none(),
        "private media grant was frozen before public head: {before:?}"
    );
    assert!(
        after.is_none(),
        "a late head cannot change the mixed commit: {after:?}"
    );
    core.shutdown().await;
}

#[tokio::test]
async fn a_closed_proxy_marks_the_document_the_guard_answered_with_its_error_page() {
    let (failure, body) = failure_after(
        "guard-failure-closed",
        &closed_proxy().await,
        "http://93.184.216.34/",
        "http://93.184.216.34/",
    )
    .await;
    assert!(body.contains("The proxy could not be reached."), "{body}");
    assert_eq!(failure, Some(LoadFailure::Network(NetworkFailure::Proxy)));
}

#[tokio::test]
async fn a_failure_of_another_port_does_not_mark_the_document() {
    let (failure, _) = failure_after(
        "guard-failure-other-port",
        &closed_proxy().await,
        "http://93.184.216.34:8081/",
        "http://93.184.216.34/",
    )
    .await;
    assert_eq!(failure, None);
}

#[tokio::test]
async fn a_direct_local_refusal_marks_the_document() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let page = format!("http://127.0.0.1:{port}/");
    let (core, guard, _fetch, engine) = fixture("guard-failure-local", &page, Some(port)).await;
    let service = core.shared.preview.as_ref().unwrap().service.clone();
    let label = service.page_mount("capture-page").unwrap().label;
    let hooks = engine.hooks.lock().unwrap().as_ref().unwrap().clone();
    let url: url::Url = page.parse().unwrap();
    assert!(hooks.allow_navigation(&label, &url));
    let body = through_guard(&guard, &label, &page).await;
    assert_ne!(body, "");
    assert!(hooks.page_event(
        &label,
        PageEvent::NativeCommitted {
            url,
            document: "dddddddddddddddddddddddddddddddd".into(),
        }
    ));
    assert_eq!(
        service.load_failure("capture-page"),
        Some(LoadFailure::Network(NetworkFailure::Other))
    );
    core.shutdown().await;
}

#[tokio::test]
async fn a_proxy_closing_before_its_head_marks_the_document() {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let _ = head(&mut stream).await;
    });
    let (failure, body) = failure_after(
        "guard-failure-no-head",
        &format!("http://{address}"),
        "http://93.184.216.34/",
        "http://93.184.216.34/",
    )
    .await;
    assert!(body.contains("proxy"), "{body}");
    assert_eq!(failure, Some(LoadFailure::Network(NetworkFailure::Other)));
}

#[tokio::test]
async fn a_proxy_that_answers_leaves_the_document_unmarked() {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = proxy.accept().await {
            let _ = head(&mut stream).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
        }
    });
    let (failure, body) = failure_after(
        "guard-failure-answers",
        &format!("http://{address}"),
        "http://93.184.216.34/",
        "http://93.184.216.34/",
    )
    .await;
    assert_eq!(body, "ok");
    assert_eq!(failure, None);
}

#[tokio::test]
async fn a_shared_store_refusal_cannot_transfer_one_chats_origin_to_another() {
    use vw_netguard::PageContext;
    let (core, guard, _fetch, engine) =
        fixture("guard-shared-refusal", "https://first.example/", None).await;
    let service = core.shared.preview.as_ref().unwrap().service.clone();
    let first = service.page_mount("capture-page").unwrap().label;
    service
        .open(OpenRequest {
            session_id: "other-chat".into(),
            url: "https://other.example/".parse().unwrap(),
            allowed_ports: vec![],
            downloads_dir: None,
            wait: false,
            lan: false,
        })
        .await
        .unwrap();
    let second = service.page_mount("other-chat").unwrap().label;
    let hooks = engine.hooks.lock().unwrap().as_ref().unwrap().clone();
    let target: url::Url = "http://private.test/".parse().unwrap();
    assert!(hooks.allow_navigation(&first, &target));
    assert!(hooks.allow_navigation(&second, &target));
    guard.proxy_url_for_store("web", &second).unwrap();
    let guard_page = through_guard(&guard, &first, target.as_str()).await;
    assert!(
        guard_page.contains("does not open this address"),
        "{guard_page}"
    );
    for label in [&first, &second] {
        assert!(hooks.page_event(
            label,
            PageEvent::NativeCommitted {
                url: target.clone(),
                document: "cccccccccccccccccccccccccccccccc".into(),
            }
        ));
    }
    let expected = LoadFailure::Refused(
        "The browser did not open this address because of a network access rule.".into(),
    );
    for session in ["capture-page", "other-chat"] {
        assert_eq!(service.load_failure(session), Some(expected.clone()));
    }
    // A second refusal with another chat's origin also stays behind the boundary.
    for label in [&first, &second] {
        assert!(hooks.allow_navigation(label, &target));
    }
    let context = crate::browser_guard::GuardContext::new(&core.shared);
    context.load_failed(
        &[first.clone(), second.clone()],
        "private.test",
        80,
        &GuardFailure::Refused("https://other.example requested this address".into()),
    );
    for label in [&first, &second] {
        assert!(hooks.page_event(
            label,
            PageEvent::NativeCommitted {
                url: target.clone(),
                document: "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".into(),
            }
        ));
    }
    for session in ["capture-page", "other-chat"] {
        assert_eq!(service.load_failure(session), Some(expected.clone()));
    }
    core.shutdown().await;
}

#[test]
fn a_policy_failure_never_copies_another_chats_origin_into_capture() {
    let failure = GuardFailure::Refused(
        "https://other-chat.example requested a private network address".to_owned(),
    );
    let result = load_failure(&failure);
    assert_eq!(
        result,
        LoadFailure::Refused(
            "The browser did not open this address because of a network access rule.".to_owned()
        )
    );
}

#[test]
fn every_guard_failure_is_placed_without_looking_at_words() {
    let net = LoadFailure::Network;
    for (failure, wanted) in [
        (GuardFailure::ProxyUnreachable, net(NetworkFailure::Proxy)),
        (GuardFailure::TimedOut, net(NetworkFailure::TimedOut)),
        (GuardFailure::RouteFailed, net(NetworkFailure::Other)),
        (
            GuardFailure::NameNotFound,
            net(NetworkFailure::NameNotFound),
        ),
        (
            GuardFailure::Refused("its own sentence".into()),
            LoadFailure::Refused(
                "The browser did not open this address because of a network access rule.".into(),
            ),
        ),
    ] {
        assert_eq!(load_failure(&failure), wanted, "{failure:?}");
    }
}
