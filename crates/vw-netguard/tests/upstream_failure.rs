//! The guard tells the page's owner, as a typed failure, when it answers a request with its own error page.
//! Depends on tokio and the public guard API; cargo test runs these. No Internet: the proxies are local.
//!
//! PREDICT (before the change): `PageContext` had no such report, so the guard answered the engine with its own
//! error page and nothing else in the app could tell that page from a site's own, or a name that cannot be resolved
//! from a policy refusal.
#![cfg(feature = "proxy-transports")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/client.rs"]
mod proxy_client;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use vw_netguard::{
    GuardFailure, NetGuard, PageContext, Resolve, ResolveFuture, ScopeFuture, Upstream,
};

struct Dns;
impl Resolve for Dns {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        let ip = if host == "allowed.test" {
            "93.184.215.14"
        } else {
            "10.0.0.1"
        };
        Box::pin(async move { Ok(vec![SocketAddr::new(ip.parse().unwrap(), port)]) })
    }
}

type Report = (Vec<String>, String, u16, GuardFailure);

#[derive(Default)]
struct Context(Mutex<Vec<Report>>);

impl PageContext for Context {
    fn loopback<'a>(&'a self, _: &'a str, _: u16) -> ScopeFuture<'a> {
        Box::pin(async { Ok(()) })
    }
    fn load_failed(&self, keys: &[String], host: &str, port: u16, failure: &GuardFailure) {
        let mut keys = keys.to_vec();
        keys.sort();
        self.0
            .lock()
            .unwrap()
            .push((keys, host.to_owned(), port, failure.clone()));
    }
}

fn guard(proxy: Option<&str>) -> (NetGuard, Arc<Context>) {
    let context = Arc::new(Context::default());
    let guard = NetGuard::bind(Arc::new(Dns)).unwrap();
    guard.set_upstream(Upstream::from_values(proxy, None, None, None));
    guard.set_context(context.clone());
    guard.serve();
    (guard, context)
}

/// The whole answer to a plain request for `host` that `label`'s page sent through its store's listener.
async fn answer(guard: &NetGuard, label: &str, host: &str) -> String {
    let address = proxy_client::addr(&guard.proxy_url_for_store("web", label).unwrap());
    let mut client = TcpStream::connect(address).await.unwrap();
    client
        .write_all(&proxy_client::authorize(
            address,
            format!("GET http://{host}/ HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        ))
        .await
        .unwrap();
    let mut response = String::new();
    tokio::time::timeout(
        Duration::from_secs(10),
        client.read_to_string(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    response
}

/// Connection evidence must not wait for a response head: preview can commit while a second connection is open.
#[tokio::test]
async fn forward_connection_is_recorded_before_its_response_head() {
    struct OpenContext(std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>);
    impl PageContext for OpenContext {
        fn loopback<'a>(&'a self, _: &'a str, _: u16) -> ScopeFuture<'a> {
            Box::pin(async { Ok(()) })
        }
        fn connected(&self, _: &str, _: &str, _: u16, _: &[SocketAddr]) {
            if let Some(send) = self.0.lock().unwrap().take() {
                let _ = send.send(());
            }
        }
    }
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (connected, received) = tokio::sync::oneshot::channel();
    let guard = NetGuard::bind(Arc::new(Dns)).unwrap();
    guard.set_upstream(Upstream::from_values(
        Some(&format!("http://{}", proxy.local_addr().unwrap())),
        None,
        None,
        None,
    ));
    guard.set_context(Arc::new(OpenContext(Mutex::new(Some(connected)))));
    guard.serve();
    let client_guard = guard.clone();
    let task = tokio::spawn(async move { answer(&client_guard, "page-1", "allowed.test").await });
    let (mut upstream, _) = proxy.accept().await.unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(upstream.read_u8().await.unwrap());
    }
    let before_head = tokio::time::timeout(Duration::from_secs(2), received).await;
    upstream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
        .await
        .unwrap();
    drop(upstream);
    task.await.unwrap();
    assert!(
        before_head.is_ok(),
        "pinned-address evidence arrived only after the response head"
    );
}

#[tokio::test]
async fn socket_open_does_not_grant_pinned_addresses_to_a_shared_store() {
    struct Counts(std::sync::atomic::AtomicUsize);
    impl PageContext for Counts {
        fn loopback<'a>(&'a self, _: &'a str, _: u16) -> ScopeFuture<'a> {
            Box::pin(async { Ok(()) })
        }
        fn connected(&self, _: &str, _: &str, _: u16, _: &[SocketAddr]) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut seen = Vec::new();
        while !seen.ends_with(b"\r\n\r\n") {
            seen.push(stream.read_u8().await.unwrap());
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });
    let counts = Arc::new(Counts(std::sync::atomic::AtomicUsize::new(0)));
    let guard = NetGuard::bind(Arc::new(Dns)).unwrap();
    guard.set_upstream(Upstream::from_values(
        Some(&format!("http://{address}")),
        None,
        None,
        None,
    ));
    guard.set_context(counts.clone());
    guard.serve();
    guard.proxy_url_for_store("web", "page-2").unwrap();
    answer(&guard, "page-1", "allowed.test").await;
    assert_eq!(counts.0.load(std::sync::atomic::Ordering::SeqCst), 0);
}

async fn closed_proxy() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{address}")
}

#[tokio::test]
async fn a_closed_proxy_is_reported_to_the_page_that_asked() {
    let (guard, context) = guard(Some(closed_proxy().await.as_str()));
    let response = answer(&guard, "page-1", "allowed.test").await;
    assert!(response.starts_with("HTTP/1.1 502"), "{response}");
    assert!(
        response.contains("The proxy could not be reached."),
        "{response}"
    );
    assert_eq!(
        *context.0.lock().unwrap(),
        vec![(
            vec!["page-1".to_owned()],
            "allowed.test".to_owned(),
            80,
            GuardFailure::ProxyUnreachable
        )]
    );
}

#[tokio::test]
async fn a_failure_with_two_pages_on_the_store_names_both() {
    let (guard, context) = guard(Some(closed_proxy().await.as_str()));
    // The second page joins the store; the request can be either page's.
    proxy_client::addr(&guard.proxy_url_for_store("web", "page-2").unwrap());
    answer(&guard, "page-1", "allowed.test").await;
    let reports = context.0.lock().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].0, vec!["page-1".to_owned(), "page-2".to_owned()]);
}

#[tokio::test]
async fn a_direct_local_connection_refusal_is_reported() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let (guard, context) = guard(None);
    let response = answer(&guard, "page-1", &format!("127.0.0.1:{port}")).await;
    assert!(response.starts_with("HTTP/1.1 502"), "{response}");
    assert_eq!(context.0.lock().unwrap()[0].3, GuardFailure::RouteFailed);
}

#[tokio::test]
async fn a_proxy_that_closes_before_the_response_head_is_reported() {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut seen = Vec::new();
        while !seen.ends_with(b"\r\n\r\n") {
            seen.push(stream.read_u8().await.unwrap());
        }
    });
    let (guard, context) = guard(Some(&format!("http://{address}")));
    let response = answer(&guard, "page-1", "allowed.test").await;
    assert!(response.starts_with("HTTP/1.1 502"), "{response}");
    assert_eq!(context.0.lock().unwrap()[0].3, GuardFailure::RouteFailed);
}

#[tokio::test]
async fn malformed_delimited_head_is_relayed_but_not_reported_as_a_response() {
    struct Responses(std::sync::atomic::AtomicUsize);
    impl PageContext for Responses {
        fn loopback<'a>(&'a self, _: &'a str, _: u16) -> ScopeFuture<'a> {
            Box::pin(async { Ok(()) })
        }
        fn response_received(&self, _: &str, _: &str, _: u16) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    for (line, expected) in [("garbage 200 OK", 0), ("HTTP/1.1 502 Bad Gateway", 1)] {
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = proxy.local_addr().unwrap();
        let head = format!("{line}\r\nContent-Length: 0\r\n\r\n");
        tokio::spawn(async move {
            let (mut stream, _) = proxy.accept().await.unwrap();
            let mut seen = Vec::new();
            while !seen.ends_with(b"\r\n\r\n") {
                seen.push(stream.read_u8().await.unwrap());
            }
            stream.write_all(head.as_bytes()).await.unwrap();
        });
        let context = Arc::new(Responses(std::sync::atomic::AtomicUsize::new(0)));
        let guard = NetGuard::bind(Arc::new(Dns)).unwrap();
        guard.set_upstream(Upstream::from_values(
            Some(&format!("http://{address}")),
            None,
            None,
            None,
        ));
        guard.set_context(context.clone());
        guard.serve();
        let response = answer(&guard, "page-1", "allowed.test").await;
        assert!(response.starts_with(line), "{response}");
        assert_eq!(
            context.0.load(std::sync::atomic::Ordering::SeqCst),
            expected
        );
    }
}

#[tokio::test]
async fn empty_origin_errors_are_relayed_without_a_guard_failure() {
    for status in [
        "404 Not Found",
        "502 Bad Gateway",
        "503 Service Unavailable",
    ] {
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = proxy.local_addr().unwrap();
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: 0\r\nX-Origin-Receipt: unchanged\r\n\r\n"
        );
        tokio::spawn(async move {
            let (mut stream, _) = proxy.accept().await.unwrap();
            let mut seen = Vec::new();
            while !seen.ends_with(b"\r\n\r\n") {
                seen.push(stream.read_u8().await.unwrap());
            }
            stream.write_all(head.as_bytes()).await.unwrap();
        });
        let (guard, context) = guard(Some(&format!("http://{address}")));
        let response = answer(&guard, "page-1", "allowed.test").await;
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}\r\n")),
            "{response}"
        );
        assert!(
            response.contains("X-Origin-Receipt: unchanged\r\n"),
            "{response}"
        );
        assert!(!response.contains("<html"), "{response}");
        assert!(context.0.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn proxy_authentication_failure_still_returns_407() {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut seen = Vec::new();
        while !seen.ends_with(b"\r\n\r\n") {
            seen.push(stream.read_u8().await.unwrap());
        }
        stream
            .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });
    let (guard, context) = guard(Some(&format!("http://{address}")));
    let response = answer(&guard, "page-1", "allowed.test").await;
    assert!(response.starts_with("HTTP/1.1 407"), "{response}");
    assert_eq!(context.0.lock().unwrap()[0].3, GuardFailure::RouteFailed);
}

#[tokio::test]
async fn a_proxy_that_answers_is_no_failure() {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut seen = Vec::new();
        while !seen.ends_with(b"\r\n\r\n") {
            seen.push(stream.read_u8().await.unwrap());
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });
    let (guard, context) = guard(Some(&format!("http://{address}")));
    let response = answer(&guard, "page-1", "allowed.test").await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(context.0.lock().unwrap().is_empty());
}
