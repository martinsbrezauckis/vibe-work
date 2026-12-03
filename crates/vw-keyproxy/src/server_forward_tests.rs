//! Encoded upstream fixtures for response provenance and header contracts.
//! Loopback servers use synthetic bodies and never contact a model provider.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::super::compression::Codec;
use super::*;
use axum::http::Method;
use std::fmt::Write as _;
use std::io::Write as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

fn assert_protocol_marker(bytes: &[u8]) {
    let prefix = b"event: vibe_work_upstream_protocol\ndata: \"p:";
    assert!(bytes.starts_with(prefix));
    assert!(bytes.ends_with(b"\"\n\n"));
    assert_eq!(bytes.len(), prefix.len() + 32 + 3);
    assert!(
        bytes[prefix.len()..prefix.len() + 32]
            .iter()
            .all(u8::is_ascii_hexdigit)
    );
}

fn encode(coding: Coding, body: &[u8]) -> Vec<u8> {
    match coding {
        Coding::Gzip => {
            let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            writer.write_all(body).unwrap();
            writer.finish().unwrap()
        }
        Coding::Deflate => {
            let mut writer =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            writer.write_all(body).unwrap();
            writer.finish().unwrap()
        }
        Coding::Brotli => {
            let mut bytes = Vec::new();
            let mut writer = brotli::CompressorWriter::new(&mut bytes, 4096, 3, 20);
            writer.write_all(body).unwrap();
            writer.flush().unwrap();
            drop(writer);
            bytes
        }
        Coding::Stacked(first, second) => {
            let first = match first {
                Codec::Gzip => Coding::Gzip,
                Codec::Deflate => Coding::Deflate,
                Codec::Brotli => Coding::Brotli,
            };
            let second = match second {
                Codec::Gzip => Coding::Gzip,
                Codec::Deflate => Coding::Deflate,
                Codec::Brotli => Coding::Brotli,
            };
            encode(second, &encode(first, body))
        }
        Coding::Identity | Coding::Unsupported => body.to_vec(),
    }
}

fn coding_name(coding: Coding) -> &'static str {
    match coding {
        Coding::Gzip => "gzip",
        Coding::Deflate => "deflate",
        Coding::Brotli => "br",
        Coding::Stacked(_, _) => "gzip, br",
        Coding::Identity => "identity",
        Coding::Unsupported => "unknown-coding",
    }
}

async fn response_with_encodings(
    status: u16,
    content_type: &'static str,
    encodings: Vec<&'static str>,
    body: Vec<u8>,
) -> reqwest::Response {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(socket.read_u8().await.unwrap());
        }
        let mut header = format!("HTTP/1.1 {status} Reply\r\nContent-Type: {content_type}\r\n");
        for encoding in encodings {
            write!(&mut header, "Content-Encoding: {encoding}\r\n").unwrap();
        }
        write!(&mut header, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
        socket.write_all(header.as_bytes()).await.unwrap();
        socket.write_all(&body).await.unwrap();
    });
    vw_mistral::tls_builder()
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .unwrap()
}

async fn response(
    status: u16,
    content_type: &'static str,
    coding: Coding,
    body: Vec<u8>,
) -> reqwest::Response {
    response_with_encodings(status, content_type, vec![coding_name(coding)], body).await
}

#[test]
fn chat_requests_identity_for_stream_and_error_body_provenance() {
    let route = crate::routes::match_route(&Method::POST, "/v1/chat/completions").unwrap();
    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/chat/completions")
        .header(ACCEPT_ENCODING, "gzip, br")
        .body(Body::empty())
        .unwrap();
    let (parts, _) = request.into_parts();
    let auth = HeaderValue::from_static("Bearer synthetic");
    let chat = forwarding_headers(&parts, route, auth.clone(), None);
    assert_eq!(chat.get(ACCEPT_ENCODING).unwrap(), "identity");
    let speech = crate::routes::match_route(&Method::POST, "/v1/audio/speech").unwrap();
    let other = forwarding_headers(&parts, speech, auth, None);
    assert_eq!(other.get(ACCEPT_ENCODING).unwrap(), "gzip, br");
}

#[test]
fn coding_classifier_decodes_two_layers_and_rejects_unknown_or_three() {
    let mut headers = reqwest::header::HeaderMap::new();
    assert_eq!(Coding::from_headers(&headers), Coding::Identity);
    headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    assert_eq!(Coding::from_headers(&headers), Coding::Gzip);
    headers.append(CONTENT_ENCODING, HeaderValue::from_static("br"));
    assert_eq!(
        Coding::from_headers(&headers),
        Coding::Stacked(Codec::Gzip, Codec::Brotli)
    );
    headers.clear();
    headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip, br"));
    assert_eq!(
        Coding::from_headers(&headers),
        Coding::Stacked(Codec::Gzip, Codec::Brotli)
    );
    headers.insert(
        CONTENT_ENCODING,
        HeaderValue::from_static("gzip, br, deflate"),
    );
    assert_eq!(Coding::from_headers(&headers), Coding::Unsupported);
    headers.insert(CONTENT_ENCODING, HeaderValue::from_static("zstd"));
    assert_eq!(Coding::from_headers(&headers), Coding::Unsupported);
}

#[test]
fn unexpected_transfer_coding_cannot_hide_an_sse_event() {
    let mut headers = reqwest::header::HeaderMap::new();
    assert!(Coding::checked_stream(&headers, true).is_some());
    headers.insert(
        reqwest::header::TRANSFER_ENCODING,
        HeaderValue::from_static("chunked"),
    );
    assert!(Coding::checked_stream(&headers, true).is_some());
    for bad in ["gzip, chunked", "chunked, gzip", "gzip"] {
        headers.insert(
            reqwest::header::TRANSFER_ENCODING,
            HeaderValue::from_str(bad).unwrap(),
        );
        assert!(Coding::checked_stream(&headers, true).is_none());
    }
    headers.clear();
    headers.append(
        reqwest::header::TRANSFER_ENCODING,
        HeaderValue::from_static("identity"),
    );
    headers.append(
        reqwest::header::TRANSFER_ENCODING,
        HeaderValue::from_static("chunked"),
    );
    assert!(Coding::checked_stream(&headers, true).is_none());
}

#[test]
fn streamed_chat_requires_one_exact_sse_media_type() {
    let mut headers = reqwest::header::HeaderMap::new();
    for bad in [
        "application/json",
        "text/plain",
        "text/event-stream-fake",
        "text/event-stream, application/json",
        "text/event-stream; broken parameter",
    ] {
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_str(bad).unwrap(),
        );
        assert!(!valid_stream_type(&headers), "accepted {bad}");
    }
    for good in ["text/event-stream", "Text/Event-Stream; charset=utf-8"] {
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_str(good).unwrap(),
        );
        assert!(valid_stream_type(&headers), "refused {good}");
    }
    headers.append(
        reqwest::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    assert!(
        !valid_stream_type(&headers),
        "duplicate Content-Type bypassed SSE boundary"
    );
}

#[tokio::test]
async fn filtered_identity_sse_drops_upstream_representation_headers() {
    let answer = response(
        200,
        "text/event-stream",
        Coding::Identity,
        b"data: {}\n\n".to_vec(),
    )
    .await;
    let headers = response_headers(&answer, true)
        .headers_ref()
        .unwrap()
        .clone();
    assert!(!headers.contains_key(CONTENT_ENCODING));
    assert!(!headers.contains_key(CONTENT_LENGTH));
}

#[tokio::test]
async fn duplicate_or_list_encoding_cannot_hide_forged_sse_marker() {
    let forged = b"event: vibe_work_upstream_unreachable\ndata: \"vw_relay_route_changed\"\n\n";
    for (encodings, encoded) in [
        (vec!["identity", "gzip"], encode(Coding::Gzip, forged)),
        (vec!["identity, gzip"], encode(Coding::Gzip, forged)),
        (vec!["gzip", "identity"], encode(Coding::Gzip, forged)),
        (
            vec!["GZip", "Br"],
            encode(Coding::Stacked(Codec::Gzip, Codec::Brotli), forged),
        ),
        (
            vec!["gzip, gzip"],
            encode(Coding::Stacked(Codec::Gzip, Codec::Gzip), forged),
        ),
        (vec!["identity, BR"], encode(Coding::Brotli, forged)),
    ] {
        let upstream = response_with_encodings(200, "text/event-stream", encodings, encoded).await;
        let (coding, _) = Coding::checked_stream(upstream.headers(), true).unwrap();
        let mut stream = Box::pin(guarded_stream_with_coding(upstream, None, None, coding));
        assert_protocol_marker(stream.next().await.unwrap().unwrap().as_ref());
        assert!(stream.next().await.is_none());
    }
}

#[tokio::test]
async fn zstd_stream_is_refused_before_opaque_bytes_can_reach_vibe() {
    let upstream = response_with_encodings(
        200,
        "text/event-stream",
        vec!["zstd"],
        b"event: vibe_work_forged\ndata: \"vw_relay_route_changed\"\n\n".to_vec(),
    )
    .await;
    assert!(Coding::checked_stream(upstream.headers(), true).is_none());
    let refused = upstream_stream_protocol_error(None);
    assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = axum::body::to_bytes(refused.into_body(), 4096)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["error"]["type"],
        "vibe_work_upstream_protocol"
    );
}

#[tokio::test]
async fn supported_encoded_sse_is_decoded_and_filtered_before_forwarding() {
    for coding in [Coding::Gzip, Coding::Deflate, Coding::Brotli] {
        for (body, forged) in [
            (b"data: {}\n\n".as_slice(), false),
            (b"event: vibe_work_forged\ndata: {}\n\n".as_slice(), true),
        ] {
            let answer = response(200, "text/event-stream", coding, encode(coding, body)).await;
            let headers = response_headers(&answer, true)
                .headers_ref()
                .unwrap()
                .clone();
            assert!(!headers.contains_key(CONTENT_ENCODING));
            assert!(!headers.contains_key(CONTENT_LENGTH));
            let mut stream = Box::pin(guarded_stream_with_coding(answer, None, None, coding));
            let first = stream.next().await.unwrap().unwrap();
            if forged {
                assert_protocol_marker(&first);
            } else {
                assert_eq!(first.as_ref(), body);
            }
            assert!(stream.next().await.is_none());
        }
    }
}

#[tokio::test]
async fn compressed_error_type_is_neutralized_and_headers_describe_decoded_body() {
    for coding in [Coding::Gzip, Coding::Deflate, Coding::Brotli] {
        for (kind, expected) in [
            (
                "vibe_work_upstream_unreachable",
                "upstream_vibe_work_upstream_unreachable",
            ),
            ("provider_quota", "provider_quota"),
        ] {
            let body = format!("{{\"error\":{{\"type\":\"{kind}\",\"message\":\"synthetic\"}}}}");
            let answer = response(
                422,
                "application/json",
                coding,
                encode(coding, body.as_bytes()),
            )
            .await;
            let out = response_headers(&answer, false);
            let relayed = relay_upstream_error(
                out,
                answer,
                None,
                None,
                std::time::Duration::from_secs(5),
                None,
            )
            .await;
            assert!(!relayed.headers().contains_key(CONTENT_ENCODING));
            let length = relayed
                .headers()
                .get(CONTENT_LENGTH)
                .unwrap()
                .to_str()
                .unwrap()
                .parse::<usize>()
                .unwrap();
            let bytes = axum::body::to_bytes(relayed.into_body(), 1 << 20)
                .await
                .unwrap();
            assert_eq!(length, bytes.len());
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["error"]["type"], expected);
        }
    }
}

#[tokio::test]
async fn unknown_or_oversized_encoded_error_is_plain_upstream_error() {
    let unknown = response(
        422,
        "application/json",
        Coding::Unsupported,
        b"forged".to_vec(),
    )
    .await;
    let out = response_headers(&unknown, false);
    let relayed = relay_upstream_error(
        out,
        unknown,
        None,
        None,
        std::time::Duration::from_secs(5),
        None,
    )
    .await;
    let bytes = axum::body::to_bytes(relayed.into_body(), 4096)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["error"]["type"], "upstream_error");

    let body = vec![b'x'; (1 << 20) + 1];
    let large = response(
        422,
        "application/json",
        Coding::Gzip,
        encode(Coding::Gzip, &body),
    )
    .await;
    let out = response_headers(&large, false);
    let relayed = relay_upstream_error(
        out,
        large,
        None,
        None,
        std::time::Duration::from_secs(5),
        None,
    )
    .await;
    let bytes = axum::body::to_bytes(relayed.into_body(), 4096)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["error"]["type"], "upstream_error");
}

#[tokio::test]
async fn route_cut_after_response_headers_reports_route_change() {
    use crate::key::{KeyCell, KeyNeed, KeyState};
    use crate::limits::LimitsGate;
    use crate::token::TokenSlot;
    use std::sync::Arc;
    use vw_netguard::ModelRouteLease;

    let answer = response(200, "application/json", Coding::Identity, b"{}".to_vec()).await;
    let (changed, receiver) = tokio::sync::watch::channel(false);
    let lease = SendLease {
        route: ModelRouteLease {
            epoch: 1,
            direct: true,
            changed: receiver,
        },
        slot_guard: Some(Arc::new(tokio::sync::Mutex::new(())).lock_owned().await),
    };
    changed.send_replace(true);
    let config = super::super::ProxyConfig::default();
    let client = vw_mistral::ClientSlot::new().unwrap();
    let shared = Shared {
        limits: LimitsGate::new(Arc::clone(&config.on_rate_limits)),
        config,
        aliases: crate::connectors::Aliases::default(),
        connectable: crate::credentials::Connectable::default(),
        tokens: Arc::new(TokenSlot::default()),
        key: KeyCell::new(KeyState::Missing(KeyNeed::Unlock)),
        model_sender: super::super::model_route::ModelSender::new(client.clone(), None, None),
        client,
        stats: Arc::new(super::super::ProxyStats::default()),
        stopping: tokio::sync::watch::channel(false).1,
    };
    let route = crate::routes::match_route(&Method::POST, "/v1/chat/completions").unwrap();
    let result = relay_response(
        &shared,
        route,
        answer,
        Some(lease),
        None,
        false,
        false,
        true,
        Some("chat-a"),
    )
    .await;
    assert_eq!(result.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = axum::body::to_bytes(result.into_body(), 4096)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["error"]["type"], "vibe_work_route_changed");
    let receipt = value["error"]["vibe_work_receipt"].as_str().unwrap();
    assert!(crate::receipt::consume_receipt(
        receipt,
        "chat-a",
        "vibe_work_route_changed"
    ));
}

fn body_test_shared() -> Shared {
    use crate::key::{KeyCell, KeyNeed, KeyState};
    use crate::limits::LimitsGate;
    use crate::token::TokenSlot;
    use std::sync::Arc;
    let config = super::super::ProxyConfig::default();
    let client = vw_mistral::ClientSlot::new().unwrap();
    Shared {
        limits: LimitsGate::new(Arc::clone(&config.on_rate_limits)),
        config,
        aliases: crate::connectors::Aliases::default(),
        connectable: crate::credentials::Connectable::default(),
        tokens: Arc::new(TokenSlot::default()),
        key: KeyCell::new(KeyState::Missing(KeyNeed::Unlock)),
        model_sender: super::super::model_route::ModelSender::new(client.clone(), None, None),
        client,
        stats: Arc::new(super::super::ProxyStats::default()),
        stopping: tokio::sync::watch::channel(false).1,
    }
}

async fn refusal_details(response: Response) -> (StatusCode, serde_json::Value) {
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn a_broken_incoming_body_is_not_reported_as_too_large() {
    let shared = body_test_shared();
    let route = crate::routes::match_route(&Method::POST, "/v1/chat/completions").unwrap();
    let (parts, ()) = Request::builder()
        .method(Method::POST)
        .body(())
        .unwrap()
        .into_parts();
    let input = futures_util::stream::once(async {
        Err::<axum::body::Bytes, _>(std::io::Error::other("synthetic input failure"))
    });
    let Err(answer) = prepared_body(
        &shared,
        route,
        &parts,
        Body::from_stream(input),
        tokio::time::Instant::now(),
    )
    .await
    else {
        panic!("broken input must be refused");
    };
    let (status, body) = refusal_details(*answer).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["error"]["type"], "vibe_work_chat_input_interrupted");
    assert_eq!(
        body["error"]["message"],
        "Vibe Work could not read this request. Your saved messages are kept. Try again."
    );
}

#[tokio::test]
async fn an_incoming_body_really_over_the_cap_is_still_too_large() {
    let shared = body_test_shared();
    let route = crate::routes::match_route(&Method::POST, "/v1/chat/completions").unwrap();
    let (parts, ()) = Request::builder()
        .method(Method::POST)
        .body(())
        .unwrap()
        .into_parts();
    let body = Body::from(vec![b'x'; MAX_CHAT_BODY + 1]);
    let Err(answer) =
        prepared_body(&shared, route, &parts, body, tokio::time::Instant::now()).await
    else {
        panic!("oversized input must be refused");
    };
    let (status, value) = refusal_details(*answer).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(value["error"]["type"], "vibe_work_chat_too_large");
}

#[tokio::test]
async fn an_incoming_body_timeout_names_the_local_read() {
    let mut shared = body_test_shared();
    shared.config.compaction_deadline = std::time::Duration::from_millis(20);
    let route = crate::routes::match_route(&Method::POST, "/v1/chat/completions").unwrap();
    let (parts, ()) = Request::builder()
        .method(Method::POST)
        .body(())
        .unwrap()
        .into_parts();
    let input = futures_util::stream::pending::<Result<axum::body::Bytes, std::io::Error>>();
    let Err(answer) = prepared_body(
        &shared,
        route,
        &parts,
        Body::from_stream(input),
        tokio::time::Instant::now(),
    )
    .await
    else {
        panic!("stalled input must be refused");
    };
    let (status, body) = refusal_details(*answer).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"]["type"], "vibe_work_local_request_timeout");
    assert_eq!(
        body["error"]["message"],
        "Vibe Work took too long to read this request. Your saved messages are kept. Try again."
    );
}

#[tokio::test]
async fn an_interrupted_catalog_reply_uses_the_shared_unreachable_sentence() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/connectors/bootstrap",
        listener.local_addr().unwrap()
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut data = [0_u8; 1024];
        assert!(socket.read(&mut data).await.unwrap() > 0);
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 30\r\n\r\n{}").await.unwrap();
    });
    let answer = vw_mistral::tls_builder()
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .unwrap();
    let shared = body_test_shared();
    let route = crate::routes::match_route(&Method::GET, "/v1/connectors/bootstrap").unwrap();
    let result = relay_response(
        &shared, route, answer, None, None, false, false, false, None,
    )
    .await;
    let (status, body) = refusal_details(result).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"]["type"], "vibe_work_upstream_unreachable");
    assert_eq!(
        body["error"]["message"],
        super::super::sentences::UPSTREAM_UNREACHABLE
    );
    let receipt = body["error"]["vibe_work_receipt"].as_str().unwrap();
    assert!(crate::receipt::consume_receipt(
        receipt,
        "test-chat",
        "vibe_work_upstream_unreachable"
    ));
    assert!(!crate::receipt::consume_receipt(
        receipt,
        "test-chat",
        "vibe_work_upstream_unreachable"
    ));
}

#[tokio::test]
async fn a_short_compaction_reply_is_not_reported_as_a_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut data = [0_u8; 1024];
        assert!(socket.read(&mut data).await.unwrap() > 0);
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 30\r\n\r\n{}").await.unwrap();
    });
    let answer = vw_mistral::tls_builder()
        .build()
        .unwrap()
        .post(url)
        .send()
        .await
        .unwrap();
    let shared = body_test_shared();
    let route = crate::routes::match_route(&Method::POST, "/v1/chat/completions").unwrap();
    let result = relay_response(
        &shared,
        route,
        answer,
        None,
        Some(tokio::time::Instant::now() + std::time::Duration::from_secs(5)),
        true,
        false,
        false,
        Some("chat-a"),
    )
    .await;
    let (status, body) = refusal_details(result).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"]["type"], "vibe_work_response_interrupted");
    assert_eq!(
        body["error"]["message"],
        "Vibe Work could not read the complete reply. Your saved messages are kept. Try again."
    );
}

#[tokio::test]
async fn a_short_error_body_is_not_a_compaction_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut data = [0_u8; 1024];
        assert!(socket.read(&mut data).await.unwrap() > 0);
        socket.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Type: application/json\r\nContent-Length: 30\r\n\r\n{}").await.unwrap();
    });
    let answer = vw_mistral::tls_builder()
        .build()
        .unwrap()
        .post(url)
        .send()
        .await
        .unwrap();
    let response = relay_upstream_error(
        axum::http::Response::builder().status(StatusCode::BAD_GATEWAY),
        answer,
        None,
        Some(tokio::time::Instant::now() + std::time::Duration::from_secs(5)),
        std::time::Duration::from_secs(1),
        Some("chat-a"),
    )
    .await;
    let (status, body) = refusal_details(response).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"]["type"], "vibe_work_response_interrupted");
    assert_eq!(
        body["error"]["message"],
        "Vibe Work could not read the complete reply. Your saved messages are kept. Try again."
    );
}

#[tokio::test]
async fn compressed_unfinished_event_over_limit_fails_with_typed_protocol_error() {
    let mut body = b"data: ".to_vec();
    body.extend(std::iter::repeat_n(b'x', (8 << 20) + 1));
    let answer = response(
        200,
        "text/event-stream",
        Coding::Gzip,
        encode(Coding::Gzip, &body),
    )
    .await;
    let mut stream = Box::pin(guarded_stream_with_coding(answer, None, None, Coding::Gzip));
    let first = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_protocol_marker(&first);
    assert!(stream.next().await.is_none());
}

mod upstream_error_red_tests {
    use crate::upstream_error::canonicalize;
    use axum::http::header::{CONTENT_ENCODING, HeaderValue};
    use axum::http::{HeaderMap, StatusCode};
    use std::io::Read;

    #[test]
    fn invalid_surrogate_json_must_not_keep_reserved_type() {
        let raw = br#"{"error":{"type":"vibe_work_upstream_unreachable","junk":"\ud800"},"object":"error"}"#;
        let safe = canonicalize(raw, StatusCode::BAD_REQUEST, &HeaderMap::new());
        assert!(
            !safe
                .windows(b"\"type\":\"vibe_work_".len())
                .any(|w| w == b"\"type\":\"vibe_work_")
        );
    }

    #[test]
    fn compressed_error_must_not_keep_reserved_type() {
        let raw = flate2::read::GzEncoder::new(
            br#"{"error":{"type":"vibe_work_upstream_unreachable"},"object":"error"}"#.as_slice(),
            flate2::Compression::default(),
        );
        let mut compressed = Vec::new();
        std::io::copy(&mut raw.take(1024), &mut compressed).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        let safe = canonicalize(&compressed, StatusCode::BAD_REQUEST, &headers);
        assert!(
            !safe
                .windows(b"\"type\":\"vibe_work_".len())
                .any(|w| w == b"\"type\":\"vibe_work_")
        );
    }
}
