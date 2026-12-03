//! A direct connection refused before the guard can relay a response is still a typed failure.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "support/client.rs"]
mod proxy_client;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use vw_netguard::{GuardFailure, NetGuard, PageContext, Resolve, ResolveFuture, ScopeFuture};

struct Dns;
impl Resolve for Dns {
    fn resolve<'a>(&'a self, _: &'a str, port: u16) -> ResolveFuture<'a> {
        Box::pin(async move { Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))]) })
    }
}
#[derive(Default)]
struct Context(Mutex<Vec<GuardFailure>>);
impl PageContext for Context {
    fn loopback<'a>(&'a self, _: &'a str, _: u16) -> ScopeFuture<'a> {
        Box::pin(async { Ok(()) })
    }
    fn load_failed(&self, _: &[String], _: &str, _: u16, failure: &GuardFailure) {
        self.0.lock().unwrap().push(failure.clone());
    }
}
#[tokio::test]
async fn refused_direct_connection_reports_a_route_failure() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let context = Arc::new(Context::default());
    let guard = NetGuard::bind(Arc::new(Dns)).unwrap();
    guard.set_context(context.clone());
    guard.serve();
    let address = proxy_client::addr(&guard.proxy_url_for_store("web", "page").unwrap());
    let mut client = TcpStream::connect(address).await.unwrap();
    client.write_all(&proxy_client::authorize(address, format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").as_bytes())).await.unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 502"), "{response}");
    assert_eq!(*context.0.lock().unwrap(), vec![GuardFailure::RouteFailed]);
}
