//! Route-change stream framing contracts against a local model responder.
//! Depends on the private model sender and synthetic route leases; no provider key or network is used.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use axum::http::Method;
use futures_util::StreamExt;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use vw_netguard::ModelRouteLease;

fn assert_marker(bytes: &[u8], kind: &str, code: &str) -> String {
    let text = std::str::from_utf8(bytes).unwrap();
    let prefix = format!("event: {kind}\ndata: \"{code}:");
    assert!(text.starts_with(&prefix), "{text}");
    assert!(text.ends_with("\"\n\n"));
    let receipt = &text[prefix.len()..text.len() - 3];
    assert_eq!(receipt.len(), 32);
    assert!(receipt.bytes().all(|byte| byte.is_ascii_hexdigit()));
    receipt.to_owned()
}

async fn response_with_body(body: Vec<u8>) -> (reqwest::Response, watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let (release, mut released) = watch::channel(false);
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        let mut part = [0_u8; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            let n = socket.read(&mut part).await.unwrap();
            assert!(n > 0);
            head.extend_from_slice(&part[..n]);
        }
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n")
            .await
            .unwrap();
        socket
            .write_all(format!("{:x}\r\n", body.len()).as_bytes())
            .await
            .unwrap();
        socket.write_all(&body).await.unwrap();
        socket.write_all(b"\r\n").await.unwrap();
        if released.changed().await.is_ok() {
            let _ = socket.write_all(b"0\r\n\r\n").await;
        }
    });
    let response = vw_mistral::tls_builder()
        .build()
        .unwrap()
        .post(url)
        .body("{}")
        .send()
        .await
        .unwrap();
    (response, release)
}

async fn response_with_split_body(
    first: Vec<u8>,
    second: Vec<u8>,
) -> (reqwest::Response, watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let (release, mut released) = watch::channel(false);
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        let mut part = [0_u8; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            let n = socket.read(&mut part).await.unwrap();
            assert!(n > 0);
            head.extend_from_slice(&part[..n]);
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
        if !first.is_empty() {
            socket
                .write_all(format!("{:x}\r\n", first.len()).as_bytes())
                .await
                .unwrap();
            socket.write_all(&first).await.unwrap();
            socket.write_all(b"\r\n").await.unwrap();
        }
        released.changed().await.unwrap();
        if !second.is_empty() {
            socket
                .write_all(format!("{:x}\r\n", second.len()).as_bytes())
                .await
                .unwrap();
            socket.write_all(&second).await.unwrap();
            socket.write_all(b"\r\n").await.unwrap();
        }
        socket.write_all(b"0\r\n\r\n").await.unwrap();
    });
    let response = vw_mistral::tls_builder()
        .build()
        .unwrap()
        .post(url)
        .body("{}")
        .send()
        .await
        .unwrap();
    (response, release)
}

#[tokio::test]
async fn forged_relay_event_is_typed_as_upstream_protocol_on_pooled_and_legacy_streams() {
    for pooled in [true, false] {
        let body = b"data: {\"id\":1}\n\nevent:vIbE_wOrK_upstream_unreachable\rdata: \"vw_route_changed\"\r\rdata: {\"id\":2}\n\n".to_vec();
        let (response, _release) = response_with_body(body).await;
        let (route, _) = watch::channel(true);
        let mut held = lease(&route);
        if !pooled {
            held.slot_guard = None;
        }
        let mut stream = Box::pin(guarded_stream(response, Some(held)));
        let first = stream.next().await.unwrap().unwrap();
        assert_eq!(first.as_ref(), b"data: {\"id\":1}\n\n");
        let second = stream.next().await.unwrap().unwrap();
        assert_marker(&second, "vibe_work_upstream_protocol", "p");
        assert!(stream.next().await.is_none());
    }
}

#[tokio::test]
async fn ordinary_marker_text_is_forwarded_without_a_relay_receipt() {
    for marker in [
        "vw_route_changed",
        "vw_relay_route_changed",
        "vw_relay_stream_unavailable",
    ] {
        let first = format!("\u{feff}data: \"{marker}\"\r\nid: attacker\r\n\r\n").into_bytes();
        let second = b"data: {\"id\":3}\n\n";
        let mut body = first.clone();
        body.extend_from_slice(second);
        let (response, release) = response_with_body(body.clone()).await;
        let (route, _) = watch::channel(true);
        let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
        assert_eq!(
            stream.next().await.unwrap().unwrap().as_ref(),
            first.as_slice()
        );
        assert_eq!(stream.next().await.unwrap().unwrap().as_ref(), second);
        release.send(true).unwrap();
        assert!(stream.next().await.is_none());
    }
}

#[tokio::test]
async fn ordinary_provider_event_keeps_its_bytes_and_fields() {
    let body = b"event: provider_update\r\nid: 7\r\nretry: 20\r\ndata: {\"id\":1}\r\ndata: {\"id\":2}\r\n\r\n".to_vec();
    let (response, _release) = response_with_body(body.clone()).await;
    let (route, _) = watch::channel(true);
    let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
    assert_eq!(stream.next().await.unwrap().unwrap().as_ref(), body);
}

#[test]
fn split_crlf_and_multiline_event_cannot_hide_reserved_namespace() {
    let mut pending = b"id: 7\r\nevent: VIBE_WORK_forged\r\ndata: {\"id\":1}\r".to_vec();
    assert!(complete_sse_event(&pending).is_none());
    pending.extend_from_slice(b"\ndata: {\"id\":2}\r\n\r\n");
    assert!(!upstream_sse_event_allowed(&pending, true));
    assert_eq!(complete_sse_event(&pending), Some(pending.len()));
    // Marker-like data without a reserved event name stays upstream text; the UI requires a receipt.
    assert!(upstream_sse_event_allowed(
        b"data: \"\\u0076w_relay_route_changed\"\n\n",
        true
    ));
    assert!(!upstream_sse_event_allowed(
        b"\xef\xbb\xbfevent: ViBe_WoRk_custom\nid: 8\nretry: 2\ndata: {\"id\":1}\n\n",
        true
    ));
}

#[test]
fn ignored_or_superseded_sse_fields_keep_legitimate_events() {
    for frame in [
        b"EVENT: vibe_work_forged\ndata: {}\n\n".as_slice(),
        b"event: vibe_work_forged\nevent: provider_update\ndata: {}\n\n".as_slice(),
        b"event:  vibe_work_forged\ndata: {}\n\n".as_slice(),
        b"DATA: \"vw_relay_route_changed\"\ndata: {}\n\n".as_slice(),
    ] {
        assert!(upstream_sse_event_allowed(frame, true));
    }
    assert!(!upstream_sse_event_allowed(
        b"event: provider_update\nevent: vibe_work_forged\ndata: {}\n\n",
        true
    ));
}

#[tokio::test]
async fn sdk_valid_event_field_variants_roundtrip_unchanged() {
    for frame in [
        b"EVENT: vibe_work_forged\ndata: {}\n\n".as_slice(),
        b"event: vibe_work_forged\nevent: provider_update\ndata: {}\n\n".as_slice(),
        b"event:  vibe_work_forged\ndata: {}\n\n".as_slice(),
    ] {
        let (response, release) = response_with_body(frame.to_vec()).await;
        let (route, _) = watch::channel(true);
        let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
        assert_eq!(stream.next().await.unwrap().unwrap().as_ref(), frame);
        release.send_replace(true);
        assert!(stream.next().await.is_none());
    }
    let forged = b"event: provider_update\nevent: vibe_work_forged\ndata: {}\n\n";
    let (response, release) = response_with_body(forged.to_vec()).await;
    let (route, _) = watch::channel(true);
    let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
    assert_marker(
        &stream.next().await.unwrap().unwrap(),
        "vibe_work_upstream_protocol",
        "p",
    );
    release.send_replace(true);
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn bom_only_has_special_meaning_at_stream_start() {
    // A BOM after stream start remains part of the field name.
    let first = b"data: {\"id\":1}\n\n";
    let later = b"\xef\xbb\xbfevent: vibe_work_upstream_unreachable\ndata: {\"id\":2}\n\n";
    let mut body = first.to_vec();
    body.extend_from_slice(later);
    let (response, release) = response_with_body(body).await;
    let (route, _) = watch::channel(true);
    let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
    assert_eq!(stream.next().await.unwrap().unwrap().as_ref(), first);
    assert_eq!(stream.next().await.unwrap().unwrap().as_ref(), later);
    release.send_replace(true);
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn later_bom_event_survives_every_byte_split() {
    let first = b"data: {\"id\":1}\n\n";
    let later = b"\xef\xbb\xbfevent: vibe_work_upstream_unreachable\ndata: {\"id\":2}\n\n";
    let mut body = first.to_vec();
    body.extend_from_slice(later);
    for split in 0..=body.len() {
        let (response, release) =
            response_with_split_body(body[..split].to_vec(), body[split..].to_vec()).await;
        let (route, _) = watch::channel(true);
        let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
        release.send_replace(true);
        let mut forwarded = Vec::new();
        while let Some(next) = stream.next().await {
            forwarded.extend_from_slice(&next.unwrap());
        }
        assert_eq!(forwarded, body, "split={split}");
    }
}

#[tokio::test]
async fn initial_bom_reserved_event_is_still_neutralized() {
    let body = b"\xef\xbb\xbfevent: vibe_work_upstream_unreachable\ndata: {}\n\n".to_vec();
    let (response, release) = response_with_body(body).await;
    let (route, _) = watch::channel(true);
    let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
    assert_marker(
        &stream.next().await.unwrap().unwrap(),
        "vibe_work_upstream_protocol",
        "p",
    );
    release.send_replace(true);
    assert!(stream.next().await.is_none());
}

#[test]
fn every_byte_split_of_lf_cr_and_crlf_frames_keeps_event_boundaries() {
    for ending in ["\n", "\r", "\r\n"] {
        for (frame, allowed) in [
            (format!("data: {{}}{ending}{ending}"), true),
            (
                format!(
                    "\u{feff}id: 7{ending}event: ViBe_WoRk_forged{ending}data: {{}}{ending}{ending}"
                ),
                false,
            ),
        ] {
            let frame = frame.into_bytes();
            for split in 0..=frame.len() {
                let mut pending = frame[..split].to_vec();
                // A terminal CR is a complete line ending, even before the next byte.
                if ending == "\r" && split == frame.len() {
                    assert_eq!(complete_sse_event(&pending), Some(split));
                }
                pending.extend_from_slice(&frame[split..]);
                assert_eq!(
                    complete_sse_event(&pending),
                    Some(frame.len()),
                    "ending={ending:?}, split={split}"
                );
                assert_eq!(
                    upstream_sse_event_allowed(&pending, true),
                    allowed,
                    "ending={ending:?}, split={split}"
                );
            }
        }
    }
}

#[tokio::test]
async fn complete_cr_only_event_arrives_without_waiting_for_another_byte() {
    let frame = b"data: {}\r\r".to_vec();
    let (response, release) =
        response_with_split_body(frame.clone(), b"data: {\"next\":1}\n\n".to_vec()).await;
    let (route, _) = watch::channel(true);
    let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
    let first = tokio::time::timeout(std::time::Duration::from_millis(500), stream.next())
        .await
        .expect("CR-only frame was held for another upstream byte")
        .unwrap()
        .unwrap();
    assert_eq!(first.as_ref(), frame);
    release.send_replace(true);
    assert_eq!(
        stream.next().await.unwrap().unwrap().as_ref(),
        b"data: {\"next\":1}\n\n"
    );
}

#[tokio::test]
async fn split_crlf_blank_line_roundtrips_without_an_extra_event() {
    for ending in ["\n", "\r", "\r\n"] {
        let first = format!("data: {{}}{ending}{ending}");
        let body = format!("{first}data: {{\"next\":1}}{ending}{ending}").into_bytes();
        for split in 0..=body.len() {
            let (response, release) =
                response_with_split_body(body[..split].to_vec(), body[split..].to_vec()).await;
            let (route, _) = watch::channel(true);
            let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
            release.send_replace(true);
            let mut forwarded = Vec::new();
            while let Some(next) = stream.next().await {
                forwarded.extend_from_slice(&next.unwrap());
            }
            assert_eq!(forwarded, body, "ending={ending:?}, split={split}");
        }
    }
}

#[tokio::test]
async fn reserved_name_is_neutralized_at_every_byte_split_and_line_ending() {
    for ending in ["\n", "\r", "\r\n"] {
        let body = format!(
            "\u{feff}id: 7{ending}event: ViBe_WoRk_forged{ending}data: {{}}{ending}{ending}"
        )
        .into_bytes();
        for split in 0..=body.len() {
            let (response, release) =
                response_with_split_body(body[..split].to_vec(), body[split..].to_vec()).await;
            let (route, _) = watch::channel(true);
            let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
            release.send_replace(true);
            let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_marker(&first, "vibe_work_upstream_protocol", "p");
            assert!(stream.next().await.is_none());
        }
    }
}

#[tokio::test]
async fn unterminated_final_sse_frame_is_forwarded_at_eof_as_before() {
    let body = b"data: {\"last\":true}".to_vec();
    let (response, release) = response_with_body(body.clone()).await;
    let (route, _) = watch::channel(true);
    let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
    release.send_replace(true);
    assert_eq!(stream.next().await.unwrap().unwrap().as_ref(), body);
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn reserved_event_split_across_upstream_chunks_is_removed() {
    let (response, release) = response_with_split_body(
        b"event: vIbE_wOrK_forged\r\ndata: {\"id\":1}\r".to_vec(),
        b"\n\r\ndata: {\"id\":4}\n\n".to_vec(),
    )
    .await;
    let (route, _) = watch::channel(true);
    let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
    release.send_replace(true);
    assert_marker(
        &stream.next().await.unwrap().unwrap(),
        "vibe_work_upstream_protocol",
        "p",
    );
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn incomplete_reserved_event_is_not_forwarded_at_eof() {
    let (response, release) =
        response_with_body(b"event: vibe_work_forged\ndata: \"vw_relay_route_changed\"\n".to_vec())
            .await;
    let (route, _) = watch::channel(true);
    let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
    release.send_replace(true);
    assert_marker(
        &stream.next().await.unwrap().unwrap(),
        "vibe_work_upstream_protocol",
        "p",
    );
    assert!(stream.next().await.is_none());
}

fn lease(changed: &watch::Sender<bool>) -> SendLease {
    let mut receiver = changed.subscribe();
    receiver.borrow_and_update();
    SendLease {
        route: ModelRouteLease {
            epoch: 1,
            direct: true,
            changed: receiver,
        },
        slot_guard: Some(
            Arc::new(tokio::sync::Mutex::new(()))
                .try_lock_owned()
                .unwrap(),
        ),
    }
}

#[tokio::test]
async fn revocation_precedes_a_second_buffered_complete_event() {
    let body = b"data: {\"id\":1}\n\ndata: {\"id\":2}\n\n".to_vec();
    let (response, _release) = response_with_body(body).await;
    let (route, _) = watch::channel(true);
    let mut stream = Box::pin(guarded_stream_with_coding_for_session(
        response,
        Some(lease(&route)),
        None,
        Coding::Identity,
        Some("chat-a".to_owned()),
    ));
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.as_ref(), b"data: {\"id\":1}\n\n");
    route.send_replace(true);
    let second = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let receipt = assert_marker(&second, "vibe_work_upstream_unreachable", "r");
    assert!(!crate::receipt::consume_receipt(
        &receipt,
        "chat-b",
        "vibe_work_upstream_unreachable"
    ));
    assert!(crate::receipt::consume_receipt(
        &receipt,
        "chat-a",
        "vibe_work_upstream_unreachable"
    ));
    assert!(!crate::receipt::consume_receipt(
        &receipt,
        "chat-a",
        "vibe_work_upstream_unreachable"
    ));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn overlarge_unfinished_sse_event_fails_closed_without_a_retryable_close() {
    let mut body = b"data: ".to_vec();
    body.extend(std::iter::repeat_n(b'x', 8 * 1024 * 1024 + 1));
    let (response, _release) = response_with_body(body).await;
    let (route, _) = watch::channel(true);
    let mut stream = Box::pin(guarded_stream(response, Some(lease(&route))));
    let first = tokio::time::timeout(std::time::Duration::from_secs(4), stream.next())
        .await
        .expect("unfinished event must hit the bounded cap before responder closes")
        .unwrap()
        .unwrap();
    assert_marker(&first, "vibe_work_upstream_unreachable", "s");
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn unrelated_transport_close_keeps_its_body_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        let mut part = [0_u8; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            let n = socket.read(&mut part).await.unwrap();
            assert!(n > 0);
            head.extend_from_slice(&part[..n]);
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ndata\r\n").await.unwrap();
    });
    let response = vw_mistral::tls_builder()
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .unwrap();
    let (route, _) = watch::channel(true);
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    let mut held = lease(&route);
    held.slot_guard = Some(gate.clone().try_lock_owned().unwrap());
    let mut stream = Box::pin(guarded_stream(response, Some(held)));
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.as_ref(), b"data");
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(!error.to_string().contains("vw_route_changed"));
    assert!(gate.try_lock().is_ok(), "a failed body must free its slot");
}

#[tokio::test]
async fn legacy_overflow_keeps_its_original_midbody_close_behavior() {
    let (response, _release) = response_with_body(b"data: {\"id\":1}\n\n".to_vec()).await;
    let (route, _) = watch::channel(true);
    let mut old_path = lease(&route);
    old_path.slot_guard = None;
    let mut stream = Box::pin(guarded_stream(response, Some(old_path)));
    assert!(stream.next().await.unwrap().is_ok());
    route.send_replace(true);
    let close = stream.next().await.unwrap().unwrap_err();
    assert!(!close.to_string().contains("vw_route_changed"));
}

#[test]
fn only_streamed_chat_enters_the_model_pool() {
    let chat = crate::routes::match_route(&Method::POST, "/v1/chat/completions").unwrap();
    let conversation = crate::routes::match_route(&Method::POST, "/v1/conversations").unwrap();
    let speech = crate::routes::match_route(&Method::POST, "/v1/audio/speech").unwrap();
    assert!(super::super::forward::model_post(chat, true));
    assert!(!super::super::forward::model_post(chat, false));
    assert!(!super::super::forward::model_post(conversation, true));
    assert!(!super::super::forward::model_post(speech, true));
}

#[tokio::test]
async fn route_failure_before_headers_has_existing_type_and_nonretryable_status() {
    let response = super::super::forward::route_unreachable();
    assert_eq!(
        response.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    );
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["error"]["type"], "vibe_work_upstream_unreachable");
    assert_eq!(
        value["error"]["message"],
        "Vibe Work could not reach Mistral. Check the network or proxy settings."
    );
}

#[tokio::test]
async fn owned_route_cut_while_reading_error_body_is_typed_and_nonretryable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        let mut part = [0_u8; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            let n = socket.read(&mut part).await.unwrap();
            assert!(n > 0);
            head.extend_from_slice(&part[..n]);
        }
        socket
            .write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n9\r\n{\"error\":\r\n")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    });
    let response = vw_mistral::tls_builder()
        .build()
        .unwrap()
        .post(url)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    let (route, _) = watch::channel(true);
    let lease = lease(&route);
    route.send_replace(true);
    let out = axum::http::Response::builder().status(429);
    let passed = super::super::forward::relay_upstream_error(
        out,
        response,
        Some(lease),
        None,
        std::time::Duration::from_secs(5),
        None,
    )
    .await;
    assert_eq!(
        passed.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    );
    let bytes = axum::body::to_bytes(passed.into_body(), 4096)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["error"]["type"], "vibe_work_upstream_unreachable");
}

/// Local TLS first-event measurement. Linux only: it talks rustls to a local responder, and Windows and
/// macOS builds carry the system TLS backend alone (see the HTTPS client note in vw-mistral/Cargo.toml).
#[cfg(target_os = "linux")]
mod local_tls_measurement {
    use super::*;
    use std::io::Write as _;

    struct BenchDns;

    impl vw_netguard::Resolve for BenchDns {
        fn resolve<'a>(&'a self, _: &'a str, port: u16) -> vw_netguard::ResolveFuture<'a> {
            Box::pin(async move {
                Ok(vec![std::net::SocketAddr::new(
                    "127.0.0.1".parse().unwrap(),
                    port,
                )])
            })
        }
    }

    struct BenchDirect;

    impl vw_netguard::upstream::ProxyResolver for BenchDirect {
        fn resolve(&self, _: &str) -> Result<Vec<String>, vw_netguard::upstream::Error> {
            Ok(vec!["direct://".to_owned()])
        }
    }

    fn bench_tls() -> (tokio_rustls::TlsAcceptor, reqwest::Certificate) {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
        use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};

        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, ca_key);
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec!["api.mistral.test".to_owned()])
            .unwrap()
            .signed_by(&leaf_key, &issuer)
            .unwrap();
        let server = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(leaf.der().to_vec())],
            PrivatePkcs8KeyDer::from(leaf_key.serialize_der()).into(),
        )
        .unwrap();
        (
            tokio_rustls::TlsAcceptor::from(Arc::new(server)),
            reqwest::Certificate::from_pem(ca.pem().as_bytes()).unwrap(),
        )
    }

    async fn bench_stream_first_byte(ending: &'static str, coding: Coding) -> serde_json::Value {
        let (acceptor, ca) = bench_tls();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected = format!("data: {{}}{ending}{ending}").into_bytes();
        let frame = if coding == Coding::Gzip {
            let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            writer.write_all(&expected).unwrap();
            writer.finish().unwrap()
        } else {
            expected.clone()
        };
        let server = tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let acceptor = acceptor.clone();
                let frame = frame.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    loop {
                        let mut head = Vec::new();
                        while !head.ends_with(b"\r\n\r\n") {
                            match tls.read_u8().await {
                                Ok(byte) => head.push(byte),
                                Err(_) => return,
                            }
                        }
                        let encoding = if coding == Coding::Gzip {
                            "Content-Encoding: gzip\r\n"
                        } else {
                            ""
                        };
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{encoding}Content-Length: {}\r\n\r\n",
                            frame.len()
                        );
                        if tls.write_all(header.as_bytes()).await.is_err()
                            || tls.write_all(&frame).await.is_err()
                        {
                            return;
                        }
                    }
                });
            }
        });
        let guard = vw_netguard::NetGuard::bind_system_client(Arc::new(BenchDns)).unwrap();
        guard.set_upstream(vw_netguard::Upstream::none().with_resolver(Arc::new(BenchDirect)));
        guard.serve();
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .tls_backend_rustls()
            .add_root_certificate(ca)
            .proxy(reqwest::Proxy::all(guard.proxy_url()).unwrap())
            .http1_only()
            .build()
            .unwrap();
        let url = format!("https://api.mistral.test:{port}/stream");
        let mut samples = Vec::with_capacity(200);
        for _ in 0..200 {
            let started = std::time::Instant::now();
            let response = client.get(&url).send().await.unwrap();
            let mut stream = Box::pin(guarded_stream_with_coding(response, None, None, coding));
            let first = stream.next().await.unwrap().unwrap();
            assert_eq!(first.as_ref(), expected);
            assert!(stream.next().await.is_none());
            samples.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        server.abort();
        guard.set_enabled(false);
        let mut sorted = samples.clone();
        sorted.sort_by(f64::total_cmp);
        serde_json::json!({
            "ending": ending,
            "coding": if coding == Coding::Gzip { "gzip" } else { "identity" },
            "n": samples.len(),
            "median_ms": f64::midpoint(sorted[99], sorted[100]),
            "max_ms": sorted[199],
            "raw_ms": samples,
        })
    }

    #[tokio::test]
    #[ignore = "explicit local TLS first-event measurement"]
    async fn local_tls_sse_first_byte_all_endings_and_codings() {
        for coding in [Coding::Identity, Coding::Gzip] {
            for ending in ["\n", "\r\n", "\r"] {
                let result = bench_stream_first_byte(ending, coding).await;
                println!("LOCAL_TLS_SSE_FIRST_BYTE {result}");
            }
        }
    }
}
