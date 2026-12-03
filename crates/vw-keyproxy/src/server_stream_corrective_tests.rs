//! Stream error reasons when an owned response has already arrived.
use super::*;

#[tokio::test]
async fn compressed_owned_unfinished_event_reports_its_size() {
    use std::io::Write as _;
    let mut body = b"data: ".to_vec();
    body.extend(std::iter::repeat_n(b'x', 8 * 1024 * 1024 + 1));
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&body).unwrap();
    let (response, release) = response_with_body_coding(encoder.finish().unwrap(), true).await;
    assert_eq!(
        response.headers()[axum::http::header::CONTENT_ENCODING],
        "gzip"
    );
    let (route, _) = watch::channel(true);
    let mut stream = Box::pin(guarded_stream_with_coding_for_session(
        response,
        Some(lease(&route)),
        None,
        Coding::Gzip,
        Some("chat-a".to_owned()),
    ));
    release.send_replace(true);
    let first = tokio::time::timeout(std::time::Duration::from_secs(10), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let receipt = assert_marker(&first, "vibe_work_upstream_too_large", "s");
    assert!(crate::receipt::consume_receipt(
        &receipt,
        "chat-a",
        "vibe_work_upstream_too_large"
    ));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn owned_route_cut_while_reading_error_body_is_typed_and_nonretryable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        let mut part = [0_u8; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            let n = socket.read(&mut part).await.unwrap();
            assert!(n > 0);
            head.extend_from_slice(&part[..n]);
        }
        socket
            .write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n9\r\n{\"error\":\r\n")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    });
    let response = vw_mistral::tls_builder()
        .build()
        .unwrap()
        .post(url)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    let (route, _) = watch::channel(true);
    let lease = lease(&route);
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        route.send_replace(true);
    });
    let out = axum::http::Response::builder().status(429);
    let passed = super::super::super::forward::relay_upstream_error(
        out,
        response,
        Some(lease),
        None,
        std::time::Duration::from_secs(5),
        Some("chat-a"),
    )
    .await;
    assert_eq!(
        passed.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    );
    let bytes = axum::body::to_bytes(passed.into_body(), 4096)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["error"]["type"], "vibe_work_route_changed");
    let receipt = value["error"]["vibe_work_receipt"].as_str().unwrap();
    assert!(crate::receipt::consume_receipt(
        receipt,
        "chat-a",
        "vibe_work_route_changed"
    ));
}
