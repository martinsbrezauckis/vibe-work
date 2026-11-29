//! A configured manual proxy stays explanatory even when the native relay has not started.
#![allow(clippy::unwrap_used)]

use super::*;

#[tokio::test]
async fn native_invalid_manual_without_relay_explains_the_selected_proxy() {
    let direct = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = direct.local_addr().unwrap();
    let settings = NetworkSettings::default().with("HTTP_PROXY", Some("http://[".into()));
    let client = apply_relay(&settings, crate::tls_builder().no_proxy(), None, true)
        .resolve("invalid-manual.test", address)
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap();
    let mut request_url = reqwest::Url::parse("http://127.0.0.1/").unwrap();
    request_url.set_host(Some("invalid-manual.test")).unwrap();
    request_url.set_port(Some(address.port())).unwrap();
    let error = client.get(request_url).send().await.unwrap_err();
    assert!(
        format!("{error:?}").contains("manual proxy is not valid"),
        "{error:?}"
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), direct.accept())
            .await
            .is_err(),
        "the invalid manual proxy opened a direct socket"
    );
}
