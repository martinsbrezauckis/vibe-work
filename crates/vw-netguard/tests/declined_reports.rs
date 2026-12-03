//! A request the guard declines is reported to the page's owner with its kind: a name that cannot be resolved is not a
//! policy refusal, and a policy refusal carries the sentence its page shows.
//! Depends on tokio and the public guard API; cargo test runs these. No Internet.
//!
//! PREDICT (before the change): the guard declined both with one 403 page and one refusal text, so nothing else in the
//! app could tell a name that does not resolve from a forbidden address.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/client.rs"]
mod proxy_client;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use vw_netguard::{
    GuardFailure, NetGuard, PageContext, Resolve, ResolveFuture, ScopeFuture, Upstream,
};

struct Dns;
impl Resolve for Dns {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        if host == "gone.test" {
            return Box::pin(async { Err(std::io::Error::other("no such name")) });
        }
        Box::pin(async move { Ok(vec![SocketAddr::new("10.0.0.1".parse().unwrap(), port)]) })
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
        self.0
            .lock()
            .unwrap()
            .push((keys.to_vec(), host.to_owned(), port, failure.clone()));
    }
}

async fn answer(host: &str) -> (String, Vec<Report>) {
    let context = Arc::new(Context::default());
    let guard = NetGuard::bind(Arc::new(Dns)).unwrap();
    guard.set_upstream(Upstream::none());
    guard.set_context(context.clone());
    guard.serve();
    let address = proxy_client::addr(&guard.proxy_url_for_store("web", "page-1").unwrap());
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
    let reports = context.0.lock().unwrap().clone();
    (response, reports)
}

#[tokio::test]
async fn a_name_that_cannot_be_resolved_is_not_a_policy_refusal() {
    let (response, reports) = answer("gone.test").await;
    assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    assert_eq!(
        reports,
        vec![(
            vec!["page-1".to_owned()],
            "gone.test".to_owned(),
            80,
            GuardFailure::NameNotFound
        )]
    );
}

#[tokio::test]
async fn a_policy_refusal_is_reported_with_the_sentence_its_page_shows() {
    let (response, reports) = answer("denied.test").await;
    assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    assert_eq!(reports.len(), 1);
    let GuardFailure::Refused(sentence) = &reports[0].3 else {
        panic!("a policy refusal is not a failed route: {:?}", reports[0].3);
    };
    assert!(
        sentence.starts_with("Vibe Work's browser does not open this address: denied.test"),
        "{sentence}"
    );
    assert!(response.contains(sentence.as_str()), "{response}");
}
