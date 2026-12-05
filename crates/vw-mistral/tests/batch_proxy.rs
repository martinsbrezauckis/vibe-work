//! Batch dictation preserves a proven proxy dial failure without relabelling other failures.
#![allow(clippy::unwrap_used)]

use std::time::Duration;
use tokio::net::TcpListener;
use vw_mistral::{SpeechError, network::NetworkSettings, stt_batch};

async fn closed_address() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap()
}

async fn transcribe(client: &reqwest::Client, base: &str) -> SpeechError {
    stt_batch::transcribe(
        client,
        base,
        "synthetic-key",
        b"",
        None,
        // A refused loopback connection can take several seconds on Windows. Allow the
        // transport to report its dial error before the request deadline fires.
        Duration::from_secs(30),
    )
    .await
    .err()
    .unwrap()
}

#[tokio::test]
async fn closed_https_proxy_keeps_its_cause_in_batch_dictation() {
    let address = closed_address().await;
    let client = NetworkSettings::default()
        .with("HTTPS_PROXY", Some(format!("http://{address}")))
        .apply(vw_mistral::tls_builder().no_proxy())
        .build()
        .unwrap();
    let error = transcribe(&client, "https://dictation.invalid").await;
    assert_eq!(error, SpeechError::ProxyUnreachable);
}

#[tokio::test]
async fn direct_connection_failure_keeps_its_current_text() {
    let address = closed_address().await;
    let client = vw_mistral::tls_builder().no_proxy().build().unwrap();
    assert_eq!(
        transcribe(&client, &format!("https://{address}"))
            .await
            .to_string(),
        "Could not reach Mistral: the connection failed."
    );
}

#[tokio::test]
async fn bypassed_proxy_does_not_relabel_a_direct_failure() {
    let address = closed_address().await;
    let proxy = closed_address().await;
    let client = NetworkSettings::default()
        .with("HTTPS_PROXY", Some(format!("http://{proxy}")))
        .with("NO_PROXY", Some("dictation.test".to_owned()))
        .apply(vw_mistral::tls_builder().no_proxy())
        .resolve("dictation.test", address)
        .build()
        .unwrap();
    assert_eq!(
        transcribe(
            &client,
            &format!("https://dictation.test:{}", address.port())
        )
        .await
        .to_string(),
        "Could not reach Mistral: the connection failed."
    );
}

#[tokio::test]
async fn answered_proxy_refusal_is_not_a_proxy_dial_failure() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = proxy.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(socket.read_u8().await.unwrap());
        }
        assert!(head.starts_with(b"CONNECT dictation.invalid:443 HTTP/1.1"));
        socket
            .write_all(b"HTTP/1.1 502 Refused\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });
    let client = NetworkSettings::default()
        .with("HTTPS_PROXY", Some(format!("http://{address}")))
        .apply(vw_mistral::tls_builder().no_proxy())
        .build()
        .unwrap();
    assert_eq!(
        transcribe(&client, "https://dictation.invalid")
            .await
            .to_string(),
        "Could not reach Mistral: the connection failed."
    );
    server.await.unwrap();
}

#[tokio::test]
async fn concurrent_dictations_keep_their_own_failure_causes() {
    let proxy = closed_address().await;
    let target = closed_address().await;
    let client = NetworkSettings::default()
        .with("HTTPS_PROXY", Some(format!("http://{proxy}")))
        .with("NO_PROXY", Some("dictation.test".to_owned()))
        .apply(vw_mistral::tls_builder().no_proxy())
        .resolve("dictation.test", target)
        .build()
        .unwrap();
    let bypassed = format!("https://dictation.test:{}", target.port());
    let (proxy_error, direct_error) = tokio::join!(
        transcribe(&client, "https://dictation.invalid"),
        transcribe(&client, &bypassed)
    );
    assert_eq!(proxy_error, SpeechError::ProxyUnreachable);
    assert_eq!(
        direct_error,
        SpeechError::Network("the connection failed".to_owned())
    );
}

#[tokio::test]
async fn app_provider_requests_use_the_model_proxy_reason_for_a_closed_proxy() {
    use vw_mistral::work::images::{FetchPolicy, ImageJob, Timeouts, make};

    let proxy = closed_address().await;
    let client = NetworkSettings::default()
        .with("HTTPS_PROXY", Some(format!("http://{proxy}")))
        .apply(vw_mistral::tls_builder().no_proxy())
        .build()
        .unwrap();
    let base = "https://provider.invalid";
    let key = "synthetic-key";
    let image = ImageJob {
        model: "fixture-model",
        prompt: "An open notebook",
        source: None,
        policy: &FetchPolicy::default(),
        timeouts: Timeouts::default(),
    };
    let (models, read_aloud, image) = tokio::join!(
        vw_mistral::list_models(&client, base, key),
        vw_mistral::tts::speak(
            &client,
            base,
            key,
            "A sentence",
            vw_mistral::tts::DEFAULT_VOICE,
            Duration::from_secs(30)
        ),
        make(&client, base, key, &image),
    );
    let actual = [
        models.err().unwrap().to_string(),
        read_aloud.err().unwrap().to_string(),
        image.err().unwrap().to_string(),
    ];
    let expected = "Vibe Work could not reach the proxy. Your saved messages are kept. Check the proxy address and its port in Settings > Network, and that this computer is on the company network or VPN. Then try again.";
    assert_eq!(actual, [expected; 3]);
}
