//! Plain forwarder retains its original handling of empty and nonempty proxy-auth responses.
#![cfg(not(feature = "proxy-transports"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "support/client.rs"]
mod proxy_client;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use vw_netguard::{NetGuard, Resolve, ResolveFuture, Upstream};

struct Dns;
impl Resolve for Dns {
    fn resolve<'a>(&'a self, _: &'a str, port: u16) -> ResolveFuture<'a> {
        Box::pin(async move { Ok(vec![SocketAddr::from(([93, 184, 215, 14], port))]) })
    }
}
async fn forward(head: &'static [u8]) -> String {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        stream.write_all(head).await.unwrap();
    });
    let guard = NetGuard::bind(Arc::new(Dns)).unwrap();
    guard.set_upstream(Upstream::from_values(
        Some(&format!("http://{address}")),
        None,
        None,
        None,
    ));
    guard.serve();
    let address = proxy_client::addr(&guard.proxy_url_for_store("web", "page").unwrap());
    let mut client = TcpStream::connect(address).await.unwrap();
    client
        .write_all(&proxy_client::authorize(
            address,
            b"GET http://allowed.test/ HTTP/1.1\r\nHost: allowed.test\r\nConnection: close\r\n\r\n",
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
#[tokio::test]
async fn nonempty_proxy_auth_response_is_forwarded() {
    let response = forward(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 5\r\nX-Origin: retained\r\n\r\nhello").await;
    assert!(
        response.starts_with("HTTP/1.1 407 Proxy Authentication Required\r\n"),
        "{response}"
    );
    assert!(response.contains("X-Origin: retained\r\n"), "{response}");
    assert!(response.ends_with("hello"), "{response}");
}
#[tokio::test]
async fn empty_proxy_auth_response_keeps_its_readable_guard_page() {
    let response =
        forward(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n").await;
    assert!(
        response.starts_with("HTTP/1.1 407 Request refused\r\n"),
        "{response}"
    );
    assert!(
        response.contains(
            "The request to the checked address was refused through your proxy (status 407)."
        ),
        "{response}"
    );
}
