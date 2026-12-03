//! Reapplying saved routing and vault availability keeps active connections; real changes still withdraw them.
//! Uses the guard's subscription boundary without consulting the desktop or a model provider.

use super::*;

fn guard() -> std::io::Result<NetGuard> {
    NetGuard::bind_system_client(Arc::new(crate::SystemResolver))
}

#[test]
fn unchanged_enabled_state_preserves_both_running_requests() {
    let guard = guard().unwrap();
    let mut first = guard.inner.enabled.subscribe();
    let mut second = guard.inner.system_changed.subscribe();
    first.borrow_and_update();
    second.borrow_and_update();
    guard.set_enabled(true);
    assert!(
        !first.has_changed().unwrap(),
        "same availability cut a tunnel"
    );
    assert!(
        !second.has_changed().unwrap(),
        "same availability cut a model stream"
    );
    guard.set_enabled(false);
    assert!(first.has_changed().unwrap());
    assert!(second.has_changed().unwrap());
    assert!(!*first.borrow_and_update());
    second.borrow_and_update();
    guard.set_enabled(false);
    assert!(!first.has_changed().unwrap());
    assert!(!second.has_changed().unwrap());
    guard.set_enabled(true);
    assert!(first.has_changed().unwrap());
    assert!(second.has_changed().unwrap());
}

#[test]
fn unchanged_upstream_keeps_the_active_configuration_and_native_leases() {
    for (http, https, all, no) in [
        (None, None, None, None),
        (Some(""), Some("  "), None, Some("")),
        (None, Some("http://name:password@proxy.test:80"), None, None),
        (
            Some("socks5://proxy.test:1080"),
            None,
            None,
            Some("localhost,.test"),
        ),
        (None, None, Some("invalid://proxy"), None),
    ] {
        let guard = guard().unwrap();
        let upstream = || crate::Upstream::from_values(http, https, all, no).with_system_resolver();
        guard.set_upstream(upstream());
        let old = guard.inner.upstream.read().unwrap().clone();
        let leases = [
            guard.inner.system_changed.subscribe(),
            guard.inner.system_changed.subscribe(),
        ];
        guard.set_upstream(upstream());
        assert!(
            Arc::ptr_eq(&old, &guard.inner.upstream.read().unwrap()),
            "same saved route replaced the active upstream"
        );
        for lease in leases {
            assert!(
                !lease.has_changed().unwrap(),
                "same saved route withdrew a running chat"
            );
        }
    }
}

#[test]
fn changed_route_credentials_bypass_and_trust_replace_the_configuration() {
    let baseline = || {
        crate::Upstream::from_values(None, Some("http://name:old@proxy.test:80"), None, None)
            .with_system_resolver()
    };
    let changes = [
        crate::Upstream::from_values(None, Some("http://name:new@proxy.test:80"), None, None)
            .with_system_resolver(),
        crate::Upstream::from_values(None, Some("http://name:old@other.test:80"), None, None)
            .with_system_resolver(),
        crate::Upstream::from_values(
            None,
            Some("http://name:old@proxy.test:80"),
            None,
            Some(".test"),
        )
        .with_system_resolver(),
        baseline().with_certificates(vec![vec![1]]),
        baseline().with_proxy_certificates([("HTTPS_PROXY".into(), vec![vec![2]])].into()),
        crate::Upstream::from_values(None, Some("http://name:old@proxy.test:80"), None, None),
    ];
    for changed in changes {
        let guard = guard().unwrap();
        guard.set_upstream(baseline());
        let old = guard.inner.upstream.read().unwrap().clone();
        let first = guard.inner.system_changed.subscribe();
        let second = guard.inner.system_changed.subscribe();
        guard.set_upstream(changed);
        assert!(!Arc::ptr_eq(&old, &guard.inner.upstream.read().unwrap()));
        if cfg!(any(windows, target_os = "macos")) {
            assert!(first.has_changed().unwrap());
            assert!(second.has_changed().unwrap());
        }
    }
}

#[test]
fn unchanged_trust_and_custom_resolver_preserve_the_active_upstream() {
    struct Direct;
    impl crate::upstream::ProxyResolver for Direct {
        fn resolve(&self, _: &str) -> Result<Vec<String>, crate::upstream::Error> {
            Ok(vec!["direct://".into()])
        }
    }
    let resolver: Arc<dyn crate::upstream::ProxyResolver> = Arc::new(Direct);
    let upstream = || {
        crate::Upstream::none()
            .with_resolver(resolver.clone())
            .with_certificates(vec![vec![1]])
            .with_proxy_certificates([("HTTPS_PROXY".into(), vec![vec![2]])].into())
    };
    let guard = guard().unwrap();
    guard.set_upstream(upstream());
    let old = guard.inner.upstream.read().unwrap().clone();
    guard.set_upstream(upstream());
    assert!(Arc::ptr_eq(&old, &guard.inner.upstream.read().unwrap()));
    guard.set_upstream(
        crate::Upstream::none()
            .with_resolver(Arc::new(Direct))
            .with_certificates(vec![vec![1]])
            .with_proxy_certificates([("HTTPS_PROXY".into(), vec![vec![2]])].into()),
    );
    assert!(
        !Arc::ptr_eq(&old, &guard.inner.upstream.read().unwrap()),
        "a replacement resolver must be applied"
    );
}

#[tokio::test]
async fn reapplying_saved_settings_keeps_two_open_tunnels_exchanging_bytes() {
    use base64::Engine as _;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    struct Dns;
    impl crate::Resolve for Dns {
        fn resolve<'a>(&'a self, _: &'a str, port: u16) -> crate::ResolveFuture<'a> {
            Box::pin(async move {
                Ok(vec![SocketAddr::new(
                    "93.184.215.14".parse().unwrap(),
                    port,
                )])
            })
        }
    }
    struct Proxy(String);
    impl crate::upstream::ProxyResolver for Proxy {
        fn resolve(&self, _: &str) -> Result<Vec<String>, crate::upstream::Error> {
            Ok(vec![self.0.clone()])
        }
    }
    async fn head(stream: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            bytes.push(stream.read_u8().await.unwrap());
        }
        String::from_utf8(bytes).unwrap()
    }
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let resolver: Arc<dyn crate::upstream::ProxyResolver> =
        Arc::new(Proxy(format!("http://{}", proxy.local_addr().unwrap())));
    let upstream = || crate::Upstream::none().with_resolver(resolver.clone());
    let guard = NetGuard::bind_system_client(Arc::new(Dns)).unwrap();
    guard.set_upstream(upstream());
    guard.serve();
    let endpoint = url::Url::parse(&guard.proxy_url()).unwrap();
    let auth = base64::engine::general_purpose::STANDARD.encode(format!(
        "{}:{}",
        endpoint.username(),
        endpoint.password().unwrap()
    ));
    let mut tunnels = Vec::new();
    for _ in 0..2 {
        let mut client = TcpStream::connect(guard.addr()).await.unwrap();
        client.write_all(format!("CONNECT allowed.test:443 HTTP/1.1\r\nHost: allowed.test:443\r\nProxy-Authorization: Basic {auth}\r\n\r\n").as_bytes()).await.unwrap();
        let (mut target, _) = tokio::time::timeout(Duration::from_secs(2), proxy.accept())
            .await
            .unwrap()
            .unwrap();
        assert!(
            head(&mut target)
                .await
                .starts_with("CONNECT 93.184.215.14:443 ")
        );
        target
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .unwrap();
        assert!(head(&mut client).await.starts_with("HTTP/1.1 200"));
        tunnels.push((client, target));
    }
    // The same configure sequence is used after a network Save and vault unlock.
    guard.set_upstream(upstream());
    guard.set_enabled(true);
    for (mut client, mut target) in tunnels {
        client.write_all(b"request").await.unwrap();
        let mut request = [0; 7];
        tokio::time::timeout(Duration::from_secs(2), target.read_exact(&mut request))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&request, b"request");
        target.write_all(b"response").await.unwrap();
        let mut response = [0; 8];
        tokio::time::timeout(Duration::from_secs(2), client.read_exact(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&response, b"response");
    }
    guard.shutdown();
}
