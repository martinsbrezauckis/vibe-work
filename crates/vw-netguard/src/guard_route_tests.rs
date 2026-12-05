//! Native-route snapshot invalidation tests; uses the parent route observer and Tokio watches.

#[test]
fn changed_or_unreadable_system_proxy_revokes_old_connections_without_unlocking() {
    let (enabled, mut existing) = tokio::sync::watch::channel(true);
    let mut previous = None;
    existing.borrow_and_update();
    assert!(super::observe_system_route(
        &mut previous,
        Ok(1_u8),
        &enabled
    ));
    assert!(!existing.has_changed().unwrap());
    assert!(super::observe_system_route(
        &mut previous,
        Ok(1_u8),
        &enabled
    ));
    assert!(!existing.has_changed().unwrap());
    assert!(super::observe_system_route(
        &mut previous,
        Ok(2_u8),
        &enabled
    ));
    assert!(existing.has_changed().unwrap());
    assert!(*existing.borrow_and_update());

    enabled.send_replace(false);
    existing.borrow_and_update();
    assert!(super::observe_system_route(
        &mut previous,
        Ok(3_u8),
        &enabled
    ));
    assert!(existing.has_changed().unwrap());
    assert!(!*existing.borrow_and_update());
    assert!(!super::observe_system_route::<u8>(
        &mut previous,
        Err("unavailable"),
        &enabled
    ));
    assert!(existing.has_changed().unwrap());
    assert!(!*existing.borrow_and_update());
}

#[tokio::test]
async fn proxy_change_watcher_revokes_an_open_connection_without_a_new_accept() {
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let current = Arc::new(AtomicU8::new(1));
    let previous = Arc::new(Mutex::new(None));
    let (enabled, mut existing) = tokio::sync::watch::channel(true);
    let read = Arc::clone(&current);
    let watcher = super::watch_route(
        Arc::clone(&previous),
        enabled,
        move || Ok(read.load(Ordering::SeqCst)),
        || true,
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while previous.lock().unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    existing.borrow_and_update();
    current.store(2, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(2), existing.changed())
        .await
        .expect("the watcher did not revoke the old connection")
        .unwrap();
    assert!(*existing.borrow_and_update());
    watcher.abort();
}

#[tokio::test]
async fn system_fingerprint_churn_keeps_a_manual_proxy_connection_open() {
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let current = Arc::new(AtomicU8::new(1));
    let previous = Arc::new(Mutex::new(None));
    let (enabled, mut manual_connection) = tokio::sync::watch::channel(true);
    let (route_changed, mut system_connection) = tokio::sync::watch::channel(true);
    let read = Arc::clone(&current);
    let watcher = super::watch_route(
        Arc::clone(&previous),
        route_changed,
        move || match read.load(Ordering::SeqCst) {
            255 => Err("unavailable"),
            value => Ok(value),
        },
        || true,
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while previous.lock().unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    manual_connection.borrow_and_update();
    current.store(2, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(
        !manual_connection.has_changed().unwrap(),
        "an unrelated native route change closed a manual proxy tunnel"
    );
    assert!(*enabled.borrow());
    assert!(system_connection.has_changed().unwrap());
    assert!(*system_connection.borrow_and_update());
    current.store(255, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(!manual_connection.has_changed().unwrap());
    assert!(system_connection.has_changed().unwrap());
    assert!(*system_connection.borrow_and_update());

    let mixed = crate::Upstream::from_values(Some("http://127.0.0.1:9"), None, None, None)
        .with_system_resolver();
    assert!(!mixed.uses_system_for("http"));
    assert!(mixed.uses_system_for("https"));
    watcher.abort();
}

#[tokio::test]
async fn manual_browser_tunnel_survives_an_unrelated_system_route_notification() {
    use base64::Engine as _;
    use std::net::SocketAddr;
    use std::sync::Arc;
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
    async fn head(stream: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        loop {
            bytes.push(stream.read_u8().await.unwrap());
            if bytes.ends_with(b"\r\n\r\n") {
                return String::from_utf8(bytes).unwrap();
            }
        }
    }

    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let guard = crate::NetGuard::bind(Arc::new(Dns)).unwrap();
    guard.set_upstream(
        crate::Upstream::from_values(
            None,
            Some(&format!("http://{}", proxy.local_addr().unwrap())),
            None,
            None,
        )
        .with_system_resolver(),
    );
    guard.serve();
    let endpoint = url::Url::parse(&guard.proxy_url()).unwrap();
    let authorization = base64::engine::general_purpose::STANDARD.encode(format!(
        "{}:{}",
        endpoint.username(),
        endpoint.password().unwrap()
    ));
    let mut browser = TcpStream::connect(guard.addr()).await.unwrap();
    browser.write_all(format!(
        "CONNECT allowed.test:443 HTTP/1.1\r\nHost: allowed.test:443\r\nProxy-Authorization: Basic {authorization}\r\n\r\n"
    ).as_bytes()).await.unwrap();
    let (mut upstream, _) = tokio::time::timeout(Duration::from_secs(2), proxy.accept())
        .await
        .unwrap()
        .unwrap();
    assert!(head(&mut upstream).await.starts_with("CONNECT "));
    upstream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .unwrap();
    assert!(head(&mut browser).await.starts_with("HTTP/1.1 200"));

    guard.inner.system_changed.send_replace(true);
    tokio::time::sleep(Duration::from_millis(20)).await;
    browser.write_all(b"x").await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), upstream.read_u8())
            .await
            .unwrap()
            .unwrap(),
        b'x'
    );
    upstream.write_all(b"y").await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), browser.read_u8())
            .await
            .unwrap()
            .unwrap(),
        b'y'
    );
    guard.shutdown();
}

#[test]
fn admitted_route_is_not_revoked_by_the_next_equal_watcher_poll() {
    let (changed, _) = tokio::sync::watch::channel(true);
    let mut native_previous = Some(1_u8);
    let watched = std::sync::Mutex::new(Some(1_u8));
    assert!(super::observe_admitted_route(
        &mut native_previous,
        Ok(2_u8),
        &mut *watched.lock().unwrap(),
        &changed,
        |route| *route,
    ));
    let mut fresh = changed.subscribe();
    fresh.borrow_and_update();
    assert!(super::poll_system_route(&watched, &changed, || Ok(2_u8)));
    assert!(
        !fresh.has_changed().unwrap(),
        "a poll of the admitted route revoked its new lease"
    );
}

#[test]
fn admission_seeds_the_watcher_before_its_first_poll() {
    let (changed, _) = tokio::sync::watch::channel(true);
    let mut native_previous = None;
    let watched = std::sync::Mutex::new(None);
    assert!(super::observe_admitted_route(
        &mut native_previous,
        Ok(1_u8),
        &mut *watched.lock().unwrap(),
        &changed,
        |route| *route,
    ));
    let mut fresh = changed.subscribe();
    fresh.borrow_and_update();
    assert!(super::poll_system_route(&watched, &changed, || Ok(2_u8)));
    assert!(
        fresh.has_changed().unwrap(),
        "the first poll missed a real change after admission"
    );
}

#[test]
fn stale_poll_cannot_revoke_a_newer_admitted_route() {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    let watched = Arc::new(Mutex::new(Some(1_u8)));
    let (changed, _) = tokio::sync::watch::channel(true);
    let (captured_tx, captured_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let poll_watched = Arc::clone(&watched);
    let poll_changed = changed.clone();
    let poll = std::thread::spawn(move || {
        super::poll_system_route(&poll_watched, &poll_changed, || {
            captured_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(1_u8)
        })
    });
    let captured = captured_rx.recv_timeout(Duration::from_secs(2));
    if captured.is_err() {
        let _ = release_tx.send(());
        let _ = poll.join();
        panic!("poll did not capture its stale snapshot");
    }

    let admitted_watched = Arc::clone(&watched);
    let admitted_changed = changed.clone();
    let (fresh_tx, fresh_rx) = mpsc::channel();
    let admit = std::thread::spawn(move || {
        let mut native_previous = Some(1_u8);
        let mut admitted_snapshot = admitted_watched.lock().unwrap();
        let ok = super::observe_admitted_route(
            &mut native_previous,
            Ok(2_u8),
            &mut admitted_snapshot,
            &admitted_changed,
            |route| *route,
        );
        let mut fresh = admitted_changed.subscribe();
        fresh.borrow_and_update();
        drop(admitted_snapshot);
        fresh_tx.send((ok, fresh)).unwrap();
    });
    // The helper may serialize admission behind the poll. Always release and join
    // both workers before asserting, including on the intended red run.
    let early = fresh_rx.recv_timeout(Duration::from_millis(200));
    release_tx.send(()).unwrap();
    let poll_ok = poll.join().unwrap();
    admit.join().unwrap();
    let (admit_ok, fresh) =
        early.unwrap_or_else(|_| fresh_rx.recv_timeout(Duration::from_secs(2)).unwrap());
    assert!(poll_ok);
    assert!(admit_ok);
    assert!(super::poll_system_route(&watched, &changed, || Ok(2_u8)));
    assert!(
        !fresh.has_changed().unwrap(),
        "a stale poll or its next poll revoked the newer lease"
    );
}
