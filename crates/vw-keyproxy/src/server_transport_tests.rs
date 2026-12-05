//! Per-request retry fixtures: a refused first connection, then a local accepting upstream.
//! The hook runs only at the retry boundary and does not change process-wide network state.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::key::{KeyCell, KeyNeed, KeyState};
use crate::limits::LimitsGate;
use crate::token::TokenSlot;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn shared(key: KeyCell) -> Shared {
    let config = super::super::ProxyConfig::default();
    let client = vw_mistral::ClientSlot::new().unwrap();
    Shared {
        limits: LimitsGate::new(Arc::clone(&config.on_rate_limits)),
        config,
        aliases: crate::connectors::Aliases::default(),
        connectable: crate::credentials::Connectable::default(),
        tokens: Arc::new(TokenSlot::default()),
        key,
        model_sender: super::super::model_route::ModelSender::new(client.clone(), None, None),
        client,
        stats: Arc::new(super::super::ProxyStats::default()),
        stopping: tokio::sync::watch::channel(false).1,
    }
}

fn request(shared: &Shared, url: String) -> SendRequest<'_> {
    let captured_key = match shared.key.current() {
        KeyState::Ready(key) => key,
        KeyState::Missing(_) => panic!("test request needs a captured key"),
    };
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        "Bearer old-synthetic-key".parse().unwrap(),
    );
    SendRequest {
        shared,
        method: Method::POST,
        url,
        headers,
        body: reqwest::Body::from(r#"{"messages":[]}"#),
        pooled_model: false,
        empty_get: false,
        via_proxy: false,
        template: "/v1/chat/completions",
        session: None,
        captured_key,
        before_retry: None,
    }
}

fn reserve_refused_address() -> std::net::SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    addr
}

fn accept_retry(
    addr: std::net::SocketAddr,
    bytes: Arc<Mutex<Vec<u8>>>,
    requests: Arc<AtomicUsize>,
) {
    let socket = std::net::TcpListener::bind(addr).unwrap();
    socket.set_nonblocking(true).unwrap();
    tokio::spawn(async move {
        let listener = tokio::net::TcpListener::from_std(socket).unwrap();
        if let Ok(Ok((mut stream, _))) =
            tokio::time::timeout(Duration::from_millis(300), listener.accept()).await
        {
            let mut received = Vec::new();
            let mut chunk = [0_u8; 4096];
            while let Ok(Ok(n)) =
                tokio::time::timeout(Duration::from_millis(300), stream.read(&mut chunk)).await
            {
                if n == 0 {
                    break;
                }
                received.extend_from_slice(&chunk[..n]);
                if received.windows(4).any(|part| part == b"\r\n\r\n") {
                    requests.fetch_add(1, Ordering::SeqCst);
                    break;
                }
            }
            bytes.lock().unwrap().extend(received);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .await;
        }
    });
}

#[tokio::test]
async fn an_attachment_send_error_does_not_claim_mistral_was_unreachable() {
    let key = KeyCell::new(KeyState::Ready(Arc::new(zeroize::Zeroizing::new(
        "old-synthetic-key".to_owned(),
    ))));
    let shared = shared(key);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let upstream = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = [0_u8; 4096];
        assert!(stream.read(&mut bytes).await.unwrap() > 0);
    });
    let request = request(&shared, format!("http://{addr}/v1/chat/completions"));
    let Err(answer) = request
        .with_deadline(tokio::time::Instant::now() + Duration::from_secs(5), false)
        .await
    else {
        panic!("closed upstream must interrupt the request");
    };
    upstream.await.unwrap();
    assert_eq!(answer.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let bytes = axum::body::to_bytes(answer.into_body(), 8192)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["type"], "vibe_work_request_interrupted");
    assert_eq!(
        body["error"]["message"],
        "Vibe Work could not complete this request. Your saved messages are kept. Try again. If it keeps happening, check your network and Settings > Network."
    );
}

#[tokio::test]
async fn a_send_interrupted_after_connect_has_a_neutral_diagnosis() {
    let key = KeyCell::new(KeyState::Ready(Arc::new(zeroize::Zeroizing::new(
        "old-synthetic-key".to_owned(),
    ))));
    let shared = shared(key);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = [0_u8; 4096];
        assert!(stream.read(&mut bytes).await.unwrap() > 0);
    });
    let mut request = request(&shared, format!("http://{addr}/v1/chat/completions"));
    request.via_proxy = true;
    let Err(answer) = request.bounded().await else {
        panic!("closed upstream must interrupt the request");
    };
    server.await.unwrap();
    assert_eq!(answer.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let bytes = axum::body::to_bytes(answer.into_body(), 8192)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["type"], "vibe_work_request_interrupted");
}

#[tokio::test]
async fn a_timeout_after_connect_through_a_proxy_is_not_a_proxy_connect_failure() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = [0_u8; 1024];
        assert!(stream.read(&mut bytes).await.unwrap() > 0);
        tokio::time::sleep(Duration::from_millis(250)).await;
    });
    let error = vw_mistral::tls_builder()
        .no_proxy()
        .timeout(Duration::from_millis(100))
        .build()
        .unwrap()
        .get(format!("http://{addr}/v1/model-catalog"))
        .send()
        .await
        .unwrap_err();
    assert!(error.is_timeout());
    assert!(!error.is_connect());
    let response = answer_cause(cause(&error, true), Some("chat-a"));
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["type"], "vibe_work_request_interrupted");
    assert_eq!(
        body["error"]["message"],
        "Vibe Work could not complete this request. Your saved messages are kept. Try again. If it keeps happening, check your network and Settings > Network."
    );
    server.await.unwrap();
}

#[tokio::test]
async fn refused_first_connection_then_lock_never_sends_retry() {
    let key = KeyCell::new(KeyState::Ready(Arc::new(zeroize::Zeroizing::new(
        "old-synthetic-key".to_owned(),
    ))));
    let shared = shared(key.clone());
    let addr = reserve_refused_address();
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(AtomicUsize::new(0));
    let reached_retry = Arc::new(AtomicBool::new(false));
    let mut request = request(&shared, format!("http://{addr}/v1/chat/completions"));
    request.before_retry = Some(Box::new({
        let bytes = Arc::clone(&bytes);
        let requests = Arc::clone(&requests);
        let reached_retry = Arc::clone(&reached_retry);
        move || {
            reached_retry.store(true, Ordering::SeqCst);
            key.clear(KeyNeed::Unlock);
            accept_retry(addr, bytes, requests);
        }
    }));
    let result = request.bounded().await;
    assert!(
        reached_retry.load(Ordering::SeqCst),
        "POST must reach retry"
    );
    let Err(response) = result else {
        panic!("lock must stop the request");
    };
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("vibe_work_key_unavailable"));
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert!(
        bytes.lock().unwrap().is_empty(),
        "no key-bearing bytes left"
    );
}

#[tokio::test]
async fn refused_first_connection_then_replacement_ends_this_request() {
    let key = KeyCell::new(KeyState::Ready(Arc::new(zeroize::Zeroizing::new(
        "old-synthetic-key".to_owned(),
    ))));
    let shared = shared(key.clone());
    let addr = reserve_refused_address();
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(AtomicUsize::new(0));
    let reached_retry = Arc::new(AtomicBool::new(false));
    let mut request = request(&shared, format!("http://{addr}/v1/chat/completions"));
    request.before_retry = Some(Box::new({
        let bytes = Arc::clone(&bytes);
        let requests = Arc::clone(&requests);
        let reached_retry = Arc::clone(&reached_retry);
        move || {
            reached_retry.store(true, Ordering::SeqCst);
            key.set_key(zeroize::Zeroizing::new("new-synthetic-key".to_owned()));
            accept_retry(addr, bytes, requests);
        }
    }));
    let result = request.bounded().await;
    assert!(
        reached_retry.load(Ordering::SeqCst),
        "POST must reach retry"
    );
    let Err(response) = result else {
        panic!("replacement must stop the old request");
    };
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("vibe_work_key_unavailable"));
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    let bytes = bytes.lock().unwrap();
    assert!(
        !bytes
            .windows(b"old-synthetic-key".len())
            .any(|part| part == b"old-synthetic-key")
    );
    assert!(
        !bytes
            .windows(b"new-synthetic-key".len())
            .any(|part| part == b"new-synthetic-key")
    );
    assert!(bytes.is_empty());
}

#[tokio::test]
async fn refused_first_connection_without_key_change_retries_once() {
    let key = KeyCell::new(KeyState::Ready(Arc::new(zeroize::Zeroizing::new(
        "old-synthetic-key".to_owned(),
    ))));
    let shared = shared(key);
    let addr = reserve_refused_address();
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(AtomicUsize::new(0));
    let reached_retry = Arc::new(AtomicBool::new(false));
    let mut request = request(&shared, format!("http://{addr}/v1/chat/completions"));
    request.before_retry = Some(Box::new({
        let bytes = Arc::clone(&bytes);
        let requests = Arc::clone(&requests);
        let reached_retry = Arc::clone(&reached_retry);
        move || {
            reached_retry.store(true, Ordering::SeqCst);
            accept_retry(addr, bytes, requests);
        }
    }));
    let (response, _) = request
        .bounded()
        .await
        .unwrap_or_else(|_| panic!("retry must succeed"));
    assert!(reached_retry.load(Ordering::SeqCst));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let bytes = bytes.lock().unwrap();
    assert!(
        bytes
            .windows(b"old-synthetic-key".len())
            .any(|part| part == b"old-synthetic-key")
    );
}

#[tokio::test]
async fn captured_key_locked_before_delayed_first_send_never_leaves() {
    let key = KeyCell::new(KeyState::Ready(Arc::new(zeroize::Zeroizing::new(
        "old-synthetic-key".to_owned(),
    ))));
    let shared = shared(key.clone());
    let addr = reserve_refused_address();
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(AtomicUsize::new(0));
    accept_retry(addr, Arc::clone(&bytes), Arc::clone(&requests));
    let request = request(&shared, format!("http://{addr}/v1/chat/completions"));
    key.clear(KeyNeed::Unlock);
    let result = request.bounded().await;
    let Err(response) = result else {
        panic!("delayed send must stop after Lock");
    };
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert!(bytes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn streamed_model_post_uses_the_same_retry_key_check() {
    let key = KeyCell::new(KeyState::Ready(Arc::new(zeroize::Zeroizing::new(
        "old-synthetic-key".to_owned(),
    ))));
    let shared = shared(key.clone());
    let addr = reserve_refused_address();
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(AtomicUsize::new(0));
    let reached_retry = Arc::new(AtomicBool::new(false));
    let mut request = request(&shared, format!("http://{addr}/v1/chat/completions"));
    request.pooled_model = true;
    request.before_retry = Some(Box::new({
        let bytes = Arc::clone(&bytes);
        let requests = Arc::clone(&requests);
        let reached_retry = Arc::clone(&reached_retry);
        move || {
            reached_retry.store(true, Ordering::SeqCst);
            key.clear(KeyNeed::Unlock);
            accept_retry(addr, bytes, requests);
        }
    }));
    let result = request.bounded().await;
    assert!(reached_retry.load(Ordering::SeqCst));
    let Err(response) = result else {
        panic!("streamed model retry must stop after Lock");
    };
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert!(bytes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn deadline_request_locked_before_first_send_never_leaves() {
    let key = KeyCell::new(KeyState::Ready(Arc::new(zeroize::Zeroizing::new(
        "old-synthetic-key".to_owned(),
    ))));
    let shared = shared(key.clone());
    let addr = reserve_refused_address();
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(AtomicUsize::new(0));
    accept_retry(addr, Arc::clone(&bytes), Arc::clone(&requests));
    let request = request(&shared, format!("http://{addr}/v1/chat/completions"));
    key.clear(KeyNeed::Unlock);
    let result = request
        .with_deadline(tokio::time::Instant::now() + Duration::from_secs(5), false)
        .await;
    let Err(response) = result else {
        panic!("deadline request must stop after Lock");
    };
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("vibe_work_key_unavailable"));
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert!(bytes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn valid_large_model_reply_after_fourteen_seconds_is_forwarded() {
    let key = KeyCell::new(KeyState::Ready(Arc::new(zeroize::Zeroizing::new(
        "old-synthetic-key".to_owned(),
    ))));
    let shared = shared(key);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let upstream = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let mut chunk = [0_u8; 4096];
        while !bytes.windows(4).any(|part| part == b"\r\n\r\n") {
            let count = stream.read(&mut chunk).await.unwrap();
            assert!(count > 0, "model request ended before its headers");
            bytes.extend_from_slice(&chunk[..count]);
        }
        tokio::time::sleep(Duration::from_millis(14_250)).await;
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 14\r\n\r\ndata: [DONE]\n\n")
            .await
            .unwrap();
        String::from_utf8(bytes).unwrap()
    });
    let mut request = request(&shared, format!("http://{addr}/v1/chat/completions"));
    request.pooled_model = true;
    request.body = reqwest::Body::from(
        r#"{"model":"mistral-large-4-0","messages":[{"role":"user","content":"Keep the computer awake while you work."}],"stream":true,"tools":[{"type":"function","function":{"name":"read_aloud","parameters":{"type":"object","properties":{}}}}]}"#,
    );
    let (reply, _) = request
        .bounded()
        .await
        .unwrap_or_else(|_| panic!("a valid slow model reply must not be turned into a relay 422"));
    assert_eq!(reply.status(), StatusCode::OK);
    let sent = upstream.await.unwrap();
    assert!(sent.contains("/v1/chat/completions"));
    assert!(sent.contains("old-synthetic-key"));
}

#[tokio::test]
async fn model_header_timeout_receipt_names_the_delay() {
    let response = timed_out_waiting_for_response(Some("test-session"));
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert!(body.contains("vibe_work_model_timeout"), "{body}");
    assert!(
        body.contains("The request to Mistral timed out. Your saved messages are kept. Try again."),
        "{body}"
    );
    assert!(!body.contains("could not reach"), "{body}");
}

#[tokio::test]
async fn matching_relay_lookup_failure_is_distinct_from_a_proxy_refusal() {
    use vw_netguard::upstream::{Error, ProxyResolver};
    use vw_netguard::{NetGuard, Resolve, ResolveFuture, Upstream};

    struct Target;
    impl Resolve for Target {
        fn resolve<'a>(&'a self, _: &'a str, port: u16) -> ResolveFuture<'a> {
            Box::pin(async move { Ok(vec![std::net::SocketAddr::from(([127, 0, 0, 1], port))]) })
        }
    }

    struct Native(Result<Vec<String>, Error>);
    impl ProxyResolver for Native {
        fn resolve(&self, _: &str) -> Result<Vec<String>, Error> {
            self.0.clone()
        }
    }

    let guard = NetGuard::bind_system_client(Arc::new(Target)).expect("local relay");
    let configure = |answer| {
        guard.set_upstream(Upstream::none().with_resolver(Arc::new(Native(answer))));
    };
    configure(Err(Error::Discovery));
    guard.serve();
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(guard.proxy_url()).expect("owned relay"))
        .timeout(Duration::from_secs(8))
        .build()
        .expect("model HTTP client");
    let endpoint = "https://model.invalid/";
    let pending = guard.last_seq();
    let failed = client
        .get(endpoint)
        .send()
        .await
        .expect_err("native lookup refused");
    assert!(relay_lookup_failed(&guard, pending, endpoint, &failed));
    assert!(!relay_lookup_failed(
        &guard,
        pending,
        "https://another.invalid/",
        &failed
    ));
    assert!(!relay_lookup_failed(
        &guard,
        guard.last_seq(),
        endpoint,
        &failed
    ));

    let refusing = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("recording proxy");
    let proxy = format!("http://{}", refusing.local_addr().expect("proxy address"));
    let running = tokio::spawn(async move {
        let (mut stream, _) = refusing.accept().await.expect("the chosen proxy");
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.expect("proxy CONNECT"));
        }
        assert!(head.starts_with(b"CONNECT 127.0.0.1:443 HTTP/1.1"));
        stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .expect("recording proxy refusal");
    });
    configure(Ok(vec![proxy]));
    let fresh = guard.last_seq();
    let refused = client
        .get(endpoint)
        .send()
        .await
        .expect_err("proxy rejected CONNECT");
    running.await.expect("proxy saw the checked endpoint");
    assert!(!relay_lookup_failed(&guard, fresh, endpoint, &refused));
    assert!(!relay_lookup_failed(&guard, pending, endpoint, &refused));
}
