//! Controlled invalidation at the capture media dispatch boundary.
//! Depends on the proxy fixture in `browser_capture_proxy_tests`; called by its unit-test module.

use super::*;

enum Change {
    Close,
    Navigate,
    Replace,
}

async fn invalidation_at_send(name: &str, change: Change) {
    let (core, guard, fetch, _) = fixture(name, "https://93.184.216.34/", None).await;
    let service = fetch.service.clone();
    let original_mount = service.page_mount("capture-page").unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    guard.set_upstream(Upstream::from_values(
        Some(&format!("http://{}", proxy.local_addr().unwrap())),
        None,
        None,
        None,
    ));
    let server = tokio::spawn(async move {
        if let Ok(Ok((mut stream, _))) =
            tokio::time::timeout(Duration::from_millis(750), proxy.accept()).await
        {
            let _ = head(&mut stream).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nPNG")
                .await
                .unwrap();
            true
        } else {
            false
        }
    });
    let (reached_send, at_send) = tokio::sync::oneshot::channel();
    let (resume, continue_send) = tokio::sync::oneshot::channel();
    *fetch.before_send.lock().unwrap() = Some((reached_send, continue_send));
    let request = tokio::spawn(async move {
        let answer = fetch
            .fetch("capture-page", "http://public.test/media.png", 4096)
            .await;
        (answer, fetch.capture_refusal())
    });
    tokio::time::timeout(Duration::from_secs(4), at_send)
        .await
        .unwrap()
        .unwrap();
    match change {
        Change::Close | Change::Replace => {
            // A pending media transfer must never hold tab close longer than this bound.
            tokio::time::timeout(Duration::from_millis(500), service.close("capture-page"))
                .await
                .expect("tab close waited on capture")
                .unwrap();
            if matches!(change, Change::Replace) {
                service
                    .open(OpenRequest {
                        session_id: "capture-page".into(),
                        url: "https://93.184.216.35/".parse().unwrap(),
                        allowed_ports: vec![],
                        downloads_dir: None,
                        wait: false,
                        lan: false,
                    })
                    .await
                    .unwrap();
                assert_ne!(service.page_mount("capture-page"), Some(original_mount));
            }
        }
        Change::Navigate => {
            service
                .open(OpenRequest {
                    session_id: "capture-page".into(),
                    url: "https://93.184.216.35/".parse().unwrap(),
                    allowed_ports: vec![],
                    downloads_dir: None,
                    wait: false,
                    lan: false,
                })
                .await
                .unwrap();
            assert_eq!(service.page_mount("capture-page"), Some(original_mount));
        }
    }
    resume.send(()).unwrap();
    let (answer, refusal) = tokio::time::timeout(Duration::from_secs(4), request)
        .await
        .unwrap()
        .unwrap();
    assert!(!server.await.unwrap(), "GET reached the recording server");
    let reason = answer.unwrap_err();
    assert_eq!(
        reason,
        format!("refused: {}", vw_preview::CAPTURE_PAGE_GONE)
    );
    assert_eq!(refusal.as_deref(), Some(reason.as_str()));
    core.shutdown().await;
}

#[tokio::test]
async fn close_at_send_cancels_media_get_within_close_bound() {
    invalidation_at_send("capture-close-at-send", Change::Close).await;
}

#[tokio::test]
async fn navigate_at_send_cancels_media_get() {
    invalidation_at_send("capture-navigate-at-send", Change::Navigate).await;
}

#[tokio::test]
async fn replacement_mount_at_send_cancels_media_get() {
    invalidation_at_send("capture-replace-at-send", Change::Replace).await;
}

#[tokio::test]
async fn close_cancels_a_stalled_media_body() {
    let (core, guard, fetch, _) =
        fixture("capture-stalled-body", "https://93.184.216.34/", None).await;
    let service = fetch.service.clone();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    guard.set_upstream(Upstream::from_values(
        Some(&format!("http://{}", proxy.local_addr().unwrap())),
        None,
        None,
        None,
    ));
    let (headers_sent, headers_seen) = tokio::sync::oneshot::channel();
    let (release_body, body_released) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let _ = head(&mut stream).await;
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\n\r\nPNG")
            .await
            .unwrap();
        headers_sent.send(()).unwrap();
        let _ = body_released.await;
    });
    let request = tokio::spawn(async move {
        fetch
            .fetch("capture-page", "http://public.test/media.png", 4096)
            .await
    });
    tokio::time::timeout(Duration::from_secs(4), headers_seen)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_millis(500), service.close("capture-page"))
        .await
        .expect("tab close waited on capture")
        .unwrap();
    let reason = tokio::time::timeout(Duration::from_millis(500), request)
        .await
        .expect("body transfer continued after close")
        .unwrap()
        .unwrap_err();
    assert_eq!(
        reason,
        format!("refused: {}", vw_preview::CAPTURE_PAGE_GONE)
    );
    release_body.send(()).unwrap();
    server.await.unwrap();
    core.shutdown().await;
}
