//! Route projection and relay tests for `system`.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
const RELAY: &str = "http://local:capability@127.0.0.1:19000";
static GLOBAL_ROUTE_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn fake_server_url(host: &str, path: &str) -> reqwest::Url {
    let mut url = reqwest::Url::parse("http://127.0.0.1/").unwrap();
    url.set_host(Some(host)).unwrap();
    url.set_path(path);
    url
}

#[tokio::test]
async fn retained_client_cannot_send_to_a_rebound_relay_port() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let relay = Arc::new(super::Relay {
        endpoint: format!("http://{address}"),
        active: AtomicBool::new(true),
    });
    let owner = SystemProxy(Arc::clone(&relay));
    let client = apply_relay(
        &NetworkSettings::default(),
        crate::tls_builder().no_proxy(),
        Some(relay),
        true,
    )
    .timeout(std::time::Duration::from_secs(2))
    .build()
    .unwrap();
    let first = tokio::spawn(receipt(listener, "LIVE"));
    assert_eq!(
        client
            .get(fake_server_url("relay-lifetime.test", "/"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "LIVE"
    );
    first.await.unwrap();
    owner.clear();
    let rebound = tokio::net::TcpListener::bind(address).await.unwrap();
    assert!(
        client
            .get(fake_server_url("relay-lifetime.test", "/"))
            .send()
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), rebound.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn reviewer_owner_end_clears_global_endpoint_and_old_owner_preserves_new() {
    let _serial = GLOBAL_ROUTE_TEST.lock().await;
    let old = set_system_proxy(RELAY.into());
    let snapshot = super::RELAY.read().unwrap().clone().unwrap();
    assert_eq!(
        project(&NetworkSettings::default(), &snapshot.endpoint, true)
            .https_proxy
            .as_deref(),
        Some(RELAY)
    );
    old.clear();
    assert!(
        super::RELAY.read().unwrap().is_none(),
        "a new key-bearing client still gets the old listener"
    );
    let old = set_system_proxy(RELAY.into());
    let new_endpoint = "http://new:capability@127.0.0.1:19001";
    let new = set_system_proxy(new_endpoint.into());
    drop(old);
    assert_eq!(
        super::RELAY.read().unwrap().as_ref().unwrap().endpoint,
        new_endpoint
    );
    drop(new);
    assert!(super::RELAY.read().unwrap().is_none());
}

#[tokio::test]
async fn lazy_model_pool_must_use_its_first_services_relay_after_a_second_starts() {
    let _serial = GLOBAL_ROUTE_TEST.lock().await;
    let old_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let new_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let old = set_system_proxy(format!("http://{}", old_listener.local_addr().unwrap()));
    let new = set_system_proxy(format!("http://{}", new_listener.local_addr().unwrap()));
    // The older service carries its exact owner across the newer global registration.
    let client = old
        .lease()
        .apply_pooled_with_native(
            &NetworkSettings::default(),
            crate::tls_builder().no_proxy(),
            true,
        )
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap();
    let old_receipt = tokio::spawn(receipt(old_listener, "OLD"));
    let mut new_receipt = tokio::spawn(receipt(new_listener, "NEW"));
    let answer = client
        .post(fake_server_url("owned-relay.test", "/v1/chat/completions"))
        .header("authorization", "Bearer service-a-test-key")
        .body("{}")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    old_receipt.await.unwrap();
    let new_contact =
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut new_receipt).await;
    new_receipt.abort();
    old.clear();
    assert!(!old.lease().is_active());
    drop((old, new));
    assert_eq!(answer, "OLD", "service A's credential went through relay B");
    assert!(
        new_contact.is_err(),
        "service B received service A's model request"
    );
}

#[test]
fn automatic_windows_and_macos_clients_get_the_runtime_relay() {
    let empty = NetworkSettings::default();
    let projected = project(&empty, RELAY, true);
    assert_eq!(projected.https_proxy.as_deref(), Some(RELAY));
    assert!(
        projected
            .no_proxy
            .as_deref()
            .is_some_and(|v| v.contains("127.0.0.1"))
    );
    assert!(empty.is_empty());
}

#[test]
fn manual_proxies_and_linux_settings_are_unchanged() {
    let manual =
        NetworkSettings::default().with("HTTPS_PROXY", Some("http://manual.test:8080".into()));
    let projected = project(&manual, RELAY, true);
    assert_eq!(projected.https_proxy, manual.https_proxy);
    assert_eq!(projected.http_proxy.as_deref(), Some(RELAY));
    let all = manual.with("ALL_PROXY", Some("http://fallback.test:8080".into()));
    assert_eq!(project(&all, RELAY, true), all);
    let empty = NetworkSettings::default();
    assert_eq!(project(&empty, RELAY, false), empty);
}

#[test]
fn updater_route_needs_verified_settings_and_a_usable_https_path() {
    let empty = NetworkSettings::default();
    assert!(!route_ready_for(&empty, false, false));
    assert!(!route_ready_for(&empty, false, true));
    assert!(!route_ready_for(&empty, true, false));
    assert!(route_ready_for(&empty, true, true));
    let manual = empty
        .clone()
        .with("HTTPS_PROXY", Some("http://127.0.0.1:8080".into()));
    assert!(!route_ready_for(&manual, false, false));
    assert!(route_ready_for(&manual, true, false));
    let invalid = empty
        .clone()
        .with("HTTPS_PROXY", Some("not a proxy".into()));
    assert!(!route_ready_for(&invalid, true, true));
    let http_only = empty.with("HTTP_PROXY", Some("http://127.0.0.1:8080".into()));
    assert!(!route_ready_for(&http_only, true, false));
}

#[test]
fn automatic_projection_preserves_certificates_and_bypass() {
    let source = NetworkSettings::default()
        .with("NO_PROXY", Some("inside.test".into()))
        .with("SSL_CERT_FILE", Some("/trusted.pem".into()));
    let projected = project(&source, RELAY, true);
    assert_eq!(projected.ssl_cert_file, source.ssl_cert_file);
    assert!(
        projected
            .no_proxy
            .as_deref()
            .is_some_and(|v| v.contains("inside.test"))
    );
    assert_eq!(projected.https_proxy.as_deref(), Some(RELAY));
}

async fn receipt(listener: tokio::net::TcpListener, body: &'static str) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.unwrap());
    }
    // The local relay receives POST bodies too. Closing a Windows socket with
    // unread request bytes resets it before reqwest can consume our response.
    let body_len = String::from_utf8_lossy(&head)
        .lines()
        .find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    assert!(body_len <= 64 * 1024);
    let mut request_body = vec![0; body_len];
    stream.read_exact(&mut request_body).await.unwrap();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
    let _ = stream.shutdown().await;
}

/// A relay can keep the checked no-proxy tunnel warm across sequential requests.
/// The test server acts as an HTTP relay and counts accepted client connections.
#[tokio::test]
async fn no_proxy_requests_reuse_one_relay_connection() {
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&accepted);
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                loop {
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        match stream.read_u8().await {
                            Ok(byte) => head.push(byte),
                            Err(_) => return,
                        }
                    }
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK")
                        .await
                        .unwrap();
                }
            });
        }
    });
    let relay = Arc::new(super::Relay {
        endpoint,
        active: AtomicBool::new(true),
    });
    let client = apply_relay_mode(
        &NetworkSettings::default(),
        crate::tls_builder().no_proxy(),
        Some(relay),
        true,
        true,
    )
    .timeout(std::time::Duration::from_secs(3))
    .build()
    .unwrap();
    for _ in 0..3 {
        assert_eq!(
            client
                .get(fake_server_url("pool-route.test", "/"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "OK"
        );
    }
    server.abort();
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

/// A relay-selected scheme still gets one connection per request, even if the
/// other scheme has a manual proxy; a fully manual client keeps its existing pool.
#[tokio::test]
async fn manual_configuration_preserves_its_two_baseline_transport_modes() {
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    for fully_manual in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&accepted);
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                count.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    loop {
                        let mut head = Vec::new();
                        while !head.ends_with(b"\r\n\r\n") {
                            match stream.read_u8().await {
                                Ok(byte) => head.push(byte),
                                Err(_) => return,
                            }
                        }
                        stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK")
                            .await
                            .unwrap();
                    }
                });
            }
        });
        let settings = if fully_manual {
            NetworkSettings::default().with("ALL_PROXY", Some(endpoint.clone()))
        } else {
            NetworkSettings::default().with(
                "HTTPS_PROXY",
                Some("http://unused-manual.invalid:8080".into()),
            )
        };
        let relay = Arc::new(super::Relay {
            endpoint,
            active: AtomicBool::new(true),
        });
        let client = apply_relay(
            &settings,
            crate::tls_builder().no_proxy(),
            Some(relay),
            true,
        )
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
        for _ in 0..3 {
            assert_eq!(
                client
                    .get(fake_server_url("manual-baseline.test", "/"))
                    .send()
                    .await
                    .unwrap()
                    .text()
                    .await
                    .unwrap(),
                "OK"
            );
        }
        server.abort();
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            if fully_manual { 1 } else { 3 }
        );
    }
}

#[tokio::test]
async fn automatic_client_reaches_relay_instead_of_its_direct_destination() {
    let direct = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let direct_address = direct.local_addr().unwrap();
    let relay = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", relay.local_addr().unwrap());
    let direct_task = tokio::spawn(receipt(direct, "DIRECT"));
    let relay_task = tokio::spawn(receipt(relay, "RELAY"));
    let settings = project(&NetworkSettings::default(), &endpoint, true);
    let client = settings
        .apply(crate::tls_builder().no_proxy())
        .resolve("proxy-target.test", direct_address)
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    let answer = client
        .get(format!(
            "http://proxy-target.test:{}/receipt",
            direct_address.port()
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    direct_task.abort();
    relay_task.abort();
    assert_eq!(answer, "RELAY");
}

#[tokio::test]
async fn native_automatic_client_without_relay_cannot_open_a_direct_socket() {
    for scheme in ["http", "https"] {
        let direct = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = direct.local_addr().unwrap();
        let client = apply_relay(
            &NetworkSettings::default(),
            crate::tls_builder().no_proxy(),
            None,
            true,
        )
        .resolve("missing-relay.test", address)
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap();
        assert!(
            client
                .get(format!("{scheme}://missing-relay.test:{}/", address.port()))
                .send()
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), direct.accept())
                .await
                .is_err(),
            "automatic {scheme} route sent a direct request before the relay existed"
        );
    }
}

#[tokio::test]
async fn native_client_without_relay_can_reach_loopback() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let client = apply_relay(
        &NetworkSettings::default(),
        crate::tls_builder().no_proxy(),
        None,
        true,
    )
    .timeout(std::time::Duration::from_secs(2))
    .build()
    .unwrap();
    let receipt = tokio::spawn(receipt(listener, "LOOPBACK"));
    let answer = client
        .get(format!("http://{address}/"))
        .send()
        .await
        .unwrap();
    assert_eq!(answer.text().await.unwrap(), "LOOPBACK");
    receipt.await.unwrap();
}

#[tokio::test]
async fn native_client_without_relay_uses_manual_http_proxy() {
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", proxy.local_addr().unwrap());
    let settings = NetworkSettings::default().with("HTTP_PROXY", Some(endpoint));
    let client = apply_relay(&settings, crate::tls_builder().no_proxy(), None, true)
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap();
    let receipt = tokio::spawn(receipt(proxy, "MANUAL"));
    let answer = client
        .get(fake_server_url("manual-route.test", "/"))
        .send()
        .await
        .unwrap();
    assert_eq!(answer.text().await.unwrap(), "MANUAL");
    receipt.await.unwrap();
}

#[tokio::test]
async fn invalid_manual_http_proxy_never_opens_a_direct_socket() {
    let direct = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = direct.local_addr().unwrap();
    let settings = NetworkSettings::default().with("HTTP_PROXY", Some("http://[".into()));
    let relay = Arc::new(super::Relay {
        endpoint: "http://127.0.0.1:9".into(),
        active: AtomicBool::new(true),
    });
    let client = apply_relay(
        &settings,
        crate::tls_builder().no_proxy(),
        Some(relay),
        true,
    )
    .resolve("invalid-manual.test", address)
    .timeout(std::time::Duration::from_secs(2))
    .build()
    .unwrap();
    let receipt = tokio::spawn(receipt(direct, "DIRECT"));
    let mut request_url = fake_server_url("invalid-manual.test", "/");
    request_url.set_port(Some(address.port())).unwrap();
    let result = client.get(request_url).send().await;
    assert!(result.is_err(), "invalid manual proxy bypassed: {result:?}");
    assert!(
        format!("{:?}", result.unwrap_err()).contains("manual proxy is not valid"),
        "the refusal must explain the selected manual proxy"
    );
    receipt.abort();
}

#[tokio::test]
async fn native_retained_client_reopens_relay_after_route_change() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let route_changed = Arc::new(AtomicBool::new(false));
    let changed_for_server = Arc::clone(&route_changed);
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let body = if changed_for_server.load(Ordering::SeqCst) {
                "NEW"
            } else {
                "OLD"
            };
            tokio::spawn(async move {
                let mut pending = Vec::new();
                let mut chunk = [0_u8; 1024];
                while let Ok(size) = socket.read(&mut chunk).await {
                    if size == 0 {
                        break;
                    }
                    pending.extend_from_slice(&chunk[..size]);
                    while let Some(end) = pending.windows(4).position(|part| part == b"\r\n\r\n") {
                        pending.drain(..end + 4);
                        if socket
                                .write_all(
                                    format!(
                                        "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: keep-alive\r\n\r\n{body}"
                                    )
                                    .as_bytes(),
                                )
                                .await
                                .is_err()
                            {
                                return;
                            }
                    }
                }
            });
        }
    });
    let relay = Arc::new(super::Relay {
        endpoint: format!("http://{address}"),
        active: AtomicBool::new(true),
    });
    let owner = SystemProxy(Arc::clone(&relay));
    let client = apply_relay(
        &NetworkSettings::default(),
        crate::tls_builder().no_proxy(),
        Some(relay),
        true,
    )
    .timeout(std::time::Duration::from_secs(2))
    .build()
    .unwrap();
    let first = client
        .get(fake_server_url("route-refresh.test", "/resource"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(first, "OLD");
    route_changed.store(true, Ordering::SeqCst);
    let second = client
        .get(fake_server_url("route-refresh.test", "/resource"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        second, "NEW",
        "the retained client reused its old relay route"
    );
    owner.clear();
    server.abort();
}

#[tokio::test]
async fn native_https_only_manual_proxy_does_not_allow_direct_http() {
    let direct = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = direct.local_addr().unwrap();
    let settings =
        NetworkSettings::default().with("HTTPS_PROXY", Some("http://127.0.0.1:9".into()));
    let client = apply_relay(&settings, crate::tls_builder().no_proxy(), None, true)
        .resolve("automatic-http.test", address)
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap();
    assert!(
        client
            .get(format!("http://automatic-http.test:{}/", address.port()))
            .send()
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), direct.accept())
            .await
            .is_err(),
        "the missing automatic HTTP route opened a direct socket"
    );
}

#[tokio::test]
async fn retained_client_reaches_loopback_after_relay_owner_stops() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let relay = Arc::new(super::Relay {
        endpoint: "http://127.0.0.1:9".into(),
        active: AtomicBool::new(true),
    });
    let owner = SystemProxy(Arc::clone(&relay));
    let client = apply_relay(
        &NetworkSettings::default(),
        crate::tls_builder().no_proxy(),
        Some(relay),
        true,
    )
    .timeout(std::time::Duration::from_secs(2))
    .build()
    .unwrap();
    owner.clear();
    let receipt = tokio::spawn(receipt(listener, "LOOPBACK"));
    let answer = client
        .get(format!("http://{address}/"))
        .send()
        .await
        .unwrap();
    assert_eq!(answer.text().await.unwrap(), "LOOPBACK");
    receipt.await.unwrap();
}

#[tokio::test]
async fn retained_client_uses_manual_http_after_relay_owner_stops() {
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", proxy.local_addr().unwrap());
    let settings = NetworkSettings::default().with("HTTP_PROXY", Some(endpoint));
    let relay = Arc::new(super::Relay {
        endpoint: "http://127.0.0.1:9".into(),
        active: AtomicBool::new(true),
    });
    let owner = SystemProxy(Arc::clone(&relay));
    let client = apply_relay(
        &settings,
        crate::tls_builder().no_proxy(),
        Some(relay),
        true,
    )
    .timeout(std::time::Duration::from_secs(2))
    .build()
    .unwrap();
    owner.clear();
    let receipt = tokio::spawn(receipt(proxy, "MANUAL"));
    let answer = client
        .get(fake_server_url("manual-route.test", "/"))
        .send()
        .await
        .unwrap();
    assert_eq!(answer.text().await.unwrap(), "MANUAL");
    receipt.await.unwrap();
}

#[tokio::test]
async fn native_manual_https_proxy_still_receives_the_request_without_a_relay() {
    let direct = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = direct.local_addr().unwrap();
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = NetworkSettings::default().with(
        "HTTPS_PROXY",
        Some(format!("http://{}", proxy.local_addr().unwrap())),
    );
    let client = apply_relay(&settings, crate::tls_builder().no_proxy(), None, true)
        .resolve("manual-route.test", address)
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap();
    assert!(
        client
            .get(format!("https://manual-route.test:{}/", address.port()))
            .send()
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), proxy.accept())
            .await
            .is_ok(),
        "the manual proxy did not receive the HTTPS connection"
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), direct.accept())
            .await
            .is_err(),
        "the manual proxy was bypassed"
    );
}

#[tokio::test]
async fn explicit_no_proxy_still_bypasses_the_relay() {
    let direct = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = direct.local_addr().unwrap();
    let relay_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay = Arc::new(super::Relay {
        endpoint: format!("http://{}", relay_listener.local_addr().unwrap()),
        active: AtomicBool::new(true),
    });
    let settings = NetworkSettings::default().with("NO_PROXY", Some("no-proxy.test".into()));
    let client = apply_relay(
        &settings,
        crate::tls_builder().no_proxy(),
        Some(relay),
        true,
    )
    .resolve("no-proxy.test", address)
    .timeout(std::time::Duration::from_secs(2))
    .build()
    .unwrap();
    let direct_task = tokio::spawn(receipt(direct, "DIRECT"));
    let body = client
        .get(format!("http://no-proxy.test:{}/", address.port()))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    direct_task.await.unwrap();
    assert_eq!(body, "DIRECT");
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            relay_listener.accept()
        )
        .await
        .is_err(),
        "an explicit no-proxy choice went to the relay"
    );
}

#[tokio::test]
async fn update_client_rechecks_route_authorization_before_connecting() {
    let _serial = GLOBAL_ROUTE_TEST.lock().await;
    let direct = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = direct.local_addr().unwrap();
    super::super::install_for_launch(&NetworkSettings::default(), &NetworkSettings::default());
    super::super::authorize_update_route(true);
    let _owner = set_system_proxy(format!("http://{address}"));
    let client = super::super::current()
        .apply_update(crate::tls_builder().no_proxy())
        .resolve("route-transition.test", address)
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap();
    super::super::authorize_update_route(false);
    assert!(
        client
            .get(format!("http://route-transition.test:{}/", address.port()))
            .send()
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), direct.accept())
            .await
            .is_err(),
        "a client built before the vault transition opened a socket afterwards"
    );
    super::super::set_current(NetworkSettings::default());
}

#[cfg(windows)]
#[test]
fn windows_automatic_route_is_projected() {
    assert_eq!(
        project(&NetworkSettings::default(), RELAY, cfg!(windows))
            .https_proxy
            .as_deref(),
        Some(RELAY)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_automatic_route_is_projected() {
    assert_eq!(
        project(
            &NetworkSettings::default(),
            RELAY,
            cfg!(target_os = "macos")
        )
        .https_proxy
        .as_deref(),
        Some(RELAY)
    );
}
