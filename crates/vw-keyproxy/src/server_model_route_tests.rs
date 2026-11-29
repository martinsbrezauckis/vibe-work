//! Model-only pooled sender contracts with local HTTP responders and synthetic native route leases.
//! The sender remains private; these tests exercise admission and transport without provider keys.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::{ModelSender, SendLease};
use futures_util::StreamExt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use vw_netguard::ModelRouteLease;

struct Endpoint {
    url: String,
    connections: Arc<AtomicUsize>,
    requests: Arc<AtomicUsize>,
    credentials: Arc<std::sync::Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Endpoint {
    async fn start(redirect: Option<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let credentials = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (c, r, a) = (connections.clone(), requests.clone(), credentials.clone());
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                c.fetch_add(1, Ordering::SeqCst);
                let (r, a, redirect) = (r.clone(), a.clone(), redirect.clone());
                tokio::spawn(async move { answer_connection(stream, r, a, redirect).await });
            }
        });
        Self {
            url,
            connections,
            requests,
            credentials,
            task,
        }
    }
}

async fn answer_connection(
    mut stream: TcpStream,
    requests: Arc<AtomicUsize>,
    credentials: Arc<std::sync::Mutex<Vec<String>>>,
    redirect: Option<String>,
) {
    let mut pending = Vec::new();
    loop {
        let mut chunk = [0_u8; 4096];
        let size =
            match tokio::time::timeout(std::time::Duration::from_secs(3), stream.read(&mut chunk))
                .await
            {
                Ok(Ok(0) | Err(_)) | Err(_) => return,
                Ok(Ok(size)) => size,
            };
        pending.extend_from_slice(&chunk[..size]);
        let Some(head_end) = pending.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&pending[..head_end]);
        let content_length = head
            .lines()
            .find_map(|line| {
                if line.to_ascii_lowercase().starts_with("content-length:") {
                    line.split_once(':')
                        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let complete = head_end + 4 + content_length;
        if pending.len() < complete {
            continue;
        }
        let credential = head
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .starts_with("authorization:")
                    .then_some(line.to_owned())
            })
            .unwrap_or_default();
        credentials.lock().unwrap().push(credential);
        requests.fetch_add(1, Ordering::SeqCst);
        pending.drain(..complete);
        let answer = if let Some(location) = &redirect {
            format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n"
            )
        } else {
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\n{}".to_owned()
        };
        if stream.write_all(answer.as_bytes()).await.is_err() {
            return;
        }
    }
}

struct Route {
    epoch: Arc<AtomicU64>,
    direct: Arc<AtomicBool>,
    changed: watch::Sender<bool>,
    checks: Arc<AtomicUsize>,
}

fn native_test_owner() -> vw_mistral::network::SystemProxyLease {
    // A native sender requires the exact live relay owner before it invokes the
    // synthetic admission callback. All test destinations are loopback and bypass
    // this unused relay endpoint, so the fixture tests the sender's route logic.
    static OWNER: OnceLock<vw_mistral::network::SystemProxy> = OnceLock::new();
    OWNER
        .get_or_init(|| vw_mistral::network::set_system_proxy("http://127.0.0.1:9".into()))
        .lease()
}

impl Route {
    fn new(direct: bool) -> Self {
        Self {
            epoch: Arc::new(AtomicU64::new(1)),
            direct: Arc::new(AtomicBool::new(direct)),
            changed: watch::channel(true).0,
            checks: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn sender(&self) -> ModelSender {
        let (epoch, direct, changed, checks) = (
            self.epoch.clone(),
            self.direct.clone(),
            self.changed.clone(),
            self.checks.clone(),
        );
        ModelSender::new(
            vw_mistral::ClientSlot::new().unwrap(),
            Some(Arc::new(move || {
                checks.fetch_add(1, Ordering::SeqCst);
                let mut receiver = changed.subscribe();
                receiver.borrow_and_update();
                Ok(Some(ModelRouteLease {
                    epoch: epoch.load(Ordering::SeqCst),
                    direct: direct.load(Ordering::SeqCst),
                    changed: receiver,
                }))
            })),
            Some(native_test_owner()),
        )
    }

    fn switch(&self, direct: bool) {
        self.direct.store(direct, Ordering::SeqCst);
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.changed.send_replace(true);
    }
}

async fn send(sender: &ModelSender, url: String) -> (reqwest::Response, Option<SendLease>) {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        "Bearer synthetic-test-key".parse().unwrap(),
    );
    sender
        .send(reqwest::Method::POST, url, headers, b"{}".to_vec())
        .await
        .unwrap()
}

#[tokio::test]
async fn unconfigured_route_reuses_one_connection_for_sequential_model_posts() {
    let endpoint = Endpoint::start(None).await;
    let sender = Route::new(true).sender();
    for _ in 0..8 {
        let (response, lease) =
            send(&sender, format!("{}/v1/chat/completions", endpoint.url)).await;
        assert_eq!(response.status(), 200);
        assert!(lease.unwrap().route.direct);
        assert_eq!(response.bytes().await.unwrap().as_ref(), b"{}");
    }
    assert_eq!(endpoint.requests.load(Ordering::SeqCst), 8);
    assert_eq!(endpoint.connections.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn pac_or_manual_route_selects_the_legacy_client() {
    for _mode in ["PAC", "manual"] {
        let endpoint = Endpoint::start(None).await;
        let sender = Route::new(false).sender();
        for _ in 0..3 {
            let (response, lease) =
                send(&sender, format!("{}/v1/chat/completions", endpoint.url)).await;
            assert!(!lease.unwrap().route.direct);
            response.bytes().await.unwrap();
        }
        assert_eq!(endpoint.requests.load(Ordering::SeqCst), 3);
        // Linux's legacy client may pool; the relay's native PAC/manual transport
        // count is tested separately in vw-mistral's system tests.
        assert!((1..=3).contains(&endpoint.connections.load(Ordering::SeqCst)));
    }
}

#[tokio::test]
async fn epoch_change_revokes_old_lease_before_second_post() {
    let endpoint = Endpoint::start(None).await;
    let route = Route::new(true);
    let sender = route.sender();
    let (response, mut first) =
        send(&sender, format!("{}/v1/chat/completions", endpoint.url)).await;
    response.bytes().await.unwrap();
    let mut first = first.take().unwrap();
    first.route.changed.borrow_and_update();
    route.switch(false);
    assert!(
        first.route.changed.has_changed().unwrap(),
        "an active model stream must see route revocation"
    );
    let (response, second) = send(&sender, format!("{}/v1/chat/completions", endpoint.url)).await;
    assert!(!second.unwrap().route.direct);
    response.bytes().await.unwrap();
    assert_eq!(endpoint.connections.load(Ordering::SeqCst), 2);
    assert_eq!(endpoint.requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_second_chat_cannot_reuse_an_active_connection() {
    let endpoint = Endpoint::start(None).await;
    let sender = Arc::new(Route::new(true).sender());
    let one = {
        let sender = sender.clone();
        let url = format!("{}/v1/chat/completions", endpoint.url);
        tokio::spawn(async move { send(&sender, url).await.0.bytes().await.unwrap() })
    };
    let two = {
        let sender = sender.clone();
        let url = format!("{}/v1/chat/completions", endpoint.url);
        tokio::spawn(async move { send(&sender, url).await.0.bytes().await.unwrap() })
    };
    assert_eq!(one.await.unwrap().as_ref(), b"{}");
    assert_eq!(two.await.unwrap().as_ref(), b"{}");
    assert_eq!(endpoint.requests.load(Ordering::SeqCst), 2);
    assert!((1..=2).contains(&endpoint.connections.load(Ordering::SeqCst)));
}

#[tokio::test]
async fn redirect_never_carries_model_credential_to_another_endpoint() {
    let other = Endpoint::start(None).await;
    let source = Endpoint::start(Some(format!("{}/v1/chat/completions", other.url))).await;
    let sender = Route::new(true).sender();
    let (response, _) = send(&sender, format!("{}/v1/chat/completions", source.url)).await;
    assert_eq!(response.status(), 302);
    response.bytes().await.unwrap();
    assert_eq!(source.requests.load(Ordering::SeqCst), 1);
    assert_eq!(other.requests.load(Ordering::SeqCst), 0);
    assert_eq!(source.credentials.lock().unwrap().len(), 1);
    assert!(source.credentials.lock().unwrap()[0].contains("synthetic-test-key"));
}

#[tokio::test]
async fn unreadable_route_refuses_before_sending_a_credential() {
    let endpoint = Endpoint::start(None).await;
    let sender = ModelSender::new(
        vw_mistral::ClientSlot::new().unwrap(),
        Some(Arc::new(|| Err("native route unavailable"))),
        Some(native_test_owner()),
    );
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        "Bearer synthetic-test-key".parse().unwrap(),
    );
    assert!(
        sender
            .send(
                reqwest::Method::POST,
                format!("{}/v1/chat/completions", endpoint.url),
                headers,
                b"{}".to_vec(),
            )
            .await
            .is_err()
    );
    assert_eq!(endpoint.requests.load(Ordering::SeqCst), 0);
    assert!(endpoint.credentials.lock().unwrap().is_empty());
}

#[tokio::test]
async fn malformed_model_url_keeps_the_legacy_request_error() {
    let sender = Route::new(true).sender();
    let result = sender
        .send(
            reqwest::Method::POST,
            "not a URL".to_owned(),
            reqwest::header::HeaderMap::new(),
            b"{}".to_vec(),
        )
        .await;
    assert!(
        matches!(result, Err(super::SendError::Request(_))),
        "an invalid configured endpoint must keep its existing request error"
    );
}

#[tokio::test]
async fn linux_no_native_lease_preserves_legacy_model_posts() {
    let endpoint = Endpoint::start(None).await;
    let sender = ModelSender::new(
        vw_mistral::ClientSlot::new().unwrap(),
        Some(Arc::new(|| Ok(None))),
        None,
    );
    let (response, lease) = send(&sender, format!("{}/v1/chat/completions", endpoint.url)).await;
    assert!(lease.is_none());
    assert_eq!(response.status(), 200);
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"{}");
    assert_eq!(endpoint.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn active_model_body_stops_when_route_epoch_changes() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let responder = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        let mut part = [0_u8; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            let size = stream.read(&mut part).await.unwrap();
            assert!(size > 0);
            head.extend_from_slice(&part[..size]);
        }
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/event-stream\r\n\r\n20\r\ndata: {\"x\":1}\n\ndata: {\"partial\":\r\n",
            )
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    });
    let response = reqwest::Client::new().get(url).send().await.unwrap();
    let route = Route::new(true);
    let mut changed = route.changed.subscribe();
    changed.borrow_and_update();
    let lease = ModelRouteLease {
        epoch: 1,
        direct: true,
        changed,
    };
    let mut body = Box::pin(super::super::stream::guarded_stream(
        response,
        Some(SendLease {
            route: lease,
            slot_guard: Some(Arc::new(tokio::sync::Mutex::new(())).lock_owned().await),
        }),
    ));
    let first = tokio::time::timeout(std::time::Duration::from_secs(1), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.as_ref(), b"data: {\"x\":1}\n\n");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), body.next())
            .await
            .is_err(),
        "an incomplete SSE event must stay buffered"
    );
    route.switch(false);
    let cut = tokio::time::timeout(std::time::Duration::from_secs(1), body.next())
        .await
        .expect("route revocation must interrupt a stalled response")
        .expect("a route change must emit an SSE reason")
        .unwrap();
    let prefix = b"event: vibe_work_upstream_unreachable\ndata: \"r:";
    assert!(cut.starts_with(prefix));
    assert!(cut.ends_with(b"\"\n\n"));
    assert_eq!(cut.len(), prefix.len() + 32 + 3);
    assert!(body.next().await.is_none());
    responder.abort();
}

struct HeldEndpoint {
    url: String,
    connections: Arc<AtomicUsize>,
    release: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for HeldEndpoint {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl HeldEndpoint {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let connections = Arc::new(AtomicUsize::new(0));
        let (release, _) = watch::channel(false);
        let (count, signal) = (connections.clone(), release.clone());
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let mut signal = signal.subscribe();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut chunk = [0_u8; 1024];
                    while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                        let size = stream.read(&mut chunk).await.unwrap();
                        if size == 0 {
                            return;
                        }
                        head.extend_from_slice(&chunk[..size]);
                    }
                    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\na\r\ndata: {}\n\n\r\n").await.unwrap();
                    if !*signal.borrow() {
                        let _ = signal.changed().await;
                    }
                    let _ = stream.write_all(b"0\r\n\r\n").await;
                });
            }
        });
        Self {
            url,
            connections,
            release,
            task,
        }
    }
}

#[tokio::test]
async fn a_streaming_slot_never_hands_its_connection_to_a_newly_admitted_chat() {
    let endpoint = HeldEndpoint::start().await;
    let route = Route::new(true);
    let sender = route.sender();
    let (first_response, first_lease) = send(&sender, endpoint.url.clone()).await;
    assert!(sender.slots[0].gate.try_lock().is_err());
    let (second_response, second_lease) = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        send(&sender, endpoint.url.clone()),
    )
    .await
    .expect("the second request cannot wait for the first slot");
    assert!(sender.slots[1].gate.try_lock().is_err());
    assert_eq!(route.checks.load(Ordering::SeqCst), 2);
    assert_eq!(endpoint.connections.load(Ordering::SeqCst), 2);
    drop((first_response, first_lease, second_response, second_lease));
    assert!(sender.slots.iter().all(|slot| slot.gate.try_lock().is_ok()));
}

#[tokio::test]
async fn fifth_stream_overflows_without_waiting_for_a_pooled_slot() {
    let endpoint = HeldEndpoint::start().await;
    let route = Route::new(true);
    let sender = route.sender();
    let mut responses = Vec::new();
    for _ in 0..4 {
        responses.push(send(&sender, endpoint.url.clone()).await);
    }
    assert!(
        sender
            .slots
            .iter()
            .all(|slot| slot.gate.try_lock().is_err())
    );
    let fifth = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        send(&sender, endpoint.url.clone()),
    )
    .await
    .expect("overflow must take the legacy path immediately");
    assert!(fifth.1.as_ref().unwrap().slot_guard.is_none());
    assert_eq!(route.checks.load(Ordering::SeqCst), 5);
    assert_eq!(endpoint.connections.load(Ordering::SeqCst), 5);
    responses.push(fifth);
    drop(responses);
    assert!(sender.slots.iter().all(|slot| slot.gate.try_lock().is_ok()));
}

#[tokio::test]
async fn new_admission_after_route_change_uses_a_new_connection_while_old_stream_is_open() {
    let endpoint = HeldEndpoint::start().await;
    let route = Route::new(true);
    let sender = route.sender();
    let first = send(&sender, endpoint.url.clone()).await;
    route.switch(true);
    assert!(
        first
            .1
            .as_ref()
            .unwrap()
            .route
            .changed
            .has_changed()
            .unwrap()
    );
    let second = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        send(&sender, endpoint.url.clone()),
    )
    .await
    .expect("a changed route cannot wait for the old stream");
    assert_eq!(second.1.as_ref().unwrap().route.epoch, 2);
    assert_eq!(route.checks.load(Ordering::SeqCst), 2);
    assert_eq!(endpoint.connections.load(Ordering::SeqCst), 2);
    drop((first, second));
}

#[tokio::test]
async fn aborted_streams_release_every_slot() {
    let endpoint = HeldEndpoint::start().await;
    let sender = Route::new(true).sender();
    for _ in 0..16 {
        let (response, lease) = send(&sender, endpoint.url.clone()).await;
        let mut body = Box::pin(super::super::stream::guarded_stream(response, lease));
        assert_eq!(
            body.next().await.unwrap().unwrap().as_ref(),
            b"data: {}\n\n"
        );
        drop(body);
        assert!(sender.slots.iter().all(|slot| slot.gate.try_lock().is_ok()));
    }
    endpoint.release.send_replace(true);
}

#[tokio::test]
async fn completed_stream_releases_its_slot() {
    let endpoint = HeldEndpoint::start().await;
    let sender = Route::new(true).sender();
    let (response, lease) = send(&sender, endpoint.url.clone()).await;
    let mut body = Box::pin(super::super::stream::guarded_stream(response, lease));
    assert_eq!(
        body.next().await.unwrap().unwrap().as_ref(),
        b"data: {}\n\n"
    );
    assert!(sender.slots[0].gate.try_lock().is_err());
    endpoint.release.send_replace(true);
    assert!(body.next().await.is_none());
    assert!(sender.slots.iter().all(|slot| slot.gate.try_lock().is_ok()));
}

#[tokio::test]
async fn failed_send_releases_its_slot() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let sender = Route::new(true).sender();
    let result = sender
        .send(
            reqwest::Method::POST,
            format!("http://{address}/v1/chat/completions"),
            reqwest::header::HeaderMap::new(),
            "{}",
        )
        .await;
    assert!(matches!(result, Err(super::SendError::Request(_))));
    assert!(sender.slots.iter().all(|slot| slot.gate.try_lock().is_ok()));
}
