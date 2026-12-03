//! A discovery request may reach the upstream before the retry is refused.
//! A loopback responder receives the request and closes without sending headers.
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use vw_keyproxy::{KeyCell, KeyNeed, KeyState, ProxyConfig, ProxyHandle, TokenSlot};
use vw_mistral::network::{self, NetworkSettings};
use zeroize::Zeroizing;

#[tokio::test]
async fn a_discovery_retry_refusal_does_not_deny_the_first_send() {
    let mut incorrect = Vec::new();
    // 0: key revoked; 1: network settings rejected; 2: retry cannot reconnect.
    for case in 0..3 {
        network::set_current(NetworkSettings::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let key = KeyCell::new(KeyState::Ready(Arc::new(Zeroizing::new(
            "synthetic-key".to_owned(),
        ))));
        let upstream_key = key.clone();
        let upstream = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            let mut chunk = [0_u8; 2048];
            while !received.windows(4).any(|part| part == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                received.extend_from_slice(&chunk[..n]);
            }
            match case {
                0 => upstream_key.clear(KeyNeed::Unlock),
                1 => network::set_current(NetworkSettings::default().block_key_traffic()),
                _ => {}
            }
            received
        });
        let tokens = Arc::new(TokenSlot::default());
        let token = tokens.rotate().unwrap().to_string();
        let mut config = ProxyConfig::default();
        config.upstreams.api = format!("http://{addr}");
        let proxy = ProxyHandle::start(config, tokens, key).await.unwrap();
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("{}/v1/model-catalog", proxy.base_url()))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        let body: serde_json::Value =
            serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        let sent = upstream.await.unwrap();
        assert!(sent.starts_with(b"GET /v1/model-catalog "));
        let kind = match case {
            0 => "vibe_work_key_unavailable",
            1 => "vibe_work_network_settings_rejected",
            _ => "vibe_work_upstream_unreachable",
        };
        assert_eq!(body["error"]["type"], kind);
        let message = body["error"]["message"].as_str().unwrap();
        if message.contains("not sent")
            || message.contains("did not send")
            || message.contains("turn again")
            || message.contains("could not reach Mistral")
        {
            incorrect.push(message.to_owned());
        }
        let receipt = body["error"]["vibe_work_receipt"].as_str().unwrap();
        assert!(vw_keyproxy::consume_receipt(receipt, "chat-a", kind));
        proxy.shutdown().await;
        network::set_current(NetworkSettings::default());
    }
    assert!(incorrect.is_empty(), "{incorrect:?}");
}
