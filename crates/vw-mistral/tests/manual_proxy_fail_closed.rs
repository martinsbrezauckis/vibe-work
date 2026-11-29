//! A selected invalid manual proxy never falls through to another proxy or a direct socket.
#![allow(clippy::unwrap_used)]

use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use vw_mistral::network::NetworkSettings;

#[tokio::test]
async fn absent_manual_proxy_keeps_a_direct_loopback_request() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = [0_u8; 512];
        let _ = socket.read(&mut head).await.unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
            .await
            .unwrap();
    });
    let client = NetworkSettings::default()
        .apply(vw_mistral::tls_builder().no_proxy())
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let answer = client
        .get(format!("http://{address}/"))
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status().as_u16(), 200);
    server.await.unwrap();
}

#[tokio::test]
async fn invalid_https_proxy_precedes_a_valid_all_proxy() {
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    let contacted = tokio::spawn(async move {
        let (mut socket, _) = proxy.accept().await.unwrap();
        let mut head = [0_u8; 512];
        let _ = socket.read(&mut head).await;
        socket
            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });
    let settings = NetworkSettings::default()
        .with("HTTPS_PROXY", Some("http://[".into()))
        .with("ALL_PROXY", Some(format!("http://{address}")));
    let client = settings
        .apply(vw_mistral::tls_builder().no_proxy())
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let error = client
        .get("https://example.invalid/")
        .send()
        .await
        .unwrap_err();
    assert!(
        format!("{error:?}").contains("manual proxy is not valid"),
        "{error:?}"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), contacted)
            .await
            .is_err(),
        "invalid HTTPS proxy fell through to ALL_PROXY"
    );
}

#[tokio::test]
async fn invalid_all_proxy_cannot_open_a_direct_http_socket() {
    let direct = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = direct.local_addr().unwrap();
    let settings = NetworkSettings::default().with("ALL_PROXY", Some("http://[".into()));
    let client = settings
        .apply(vw_mistral::tls_builder().no_proxy())
        .resolve("invalid-all.test", address)
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let error = client
        .get(format!("http://invalid-all.test:{}/", address.port()))
        .send()
        .await
        .unwrap_err();
    assert!(
        format!("{error:?}").contains("manual proxy is not valid"),
        "{error:?}"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), direct.accept())
            .await
            .is_err(),
        "invalid ALL_PROXY fell through to direct"
    );
}
