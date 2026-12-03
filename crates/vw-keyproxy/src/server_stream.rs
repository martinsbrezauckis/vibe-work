//! Model response body framing and owned route-change signaling.
//! The model proxy holds each pooled slot until this stream finishes or is dropped.

use super::compression::{Coding, body_stream};
use super::model_route::SendLease;
use futures_util::StreamExt;
use std::time::Duration;

const MAX_PENDING_SSE: usize = 8 * 1024 * 1024;

#[derive(Debug)]
struct OwnedRouteChange;

impl std::fmt::Display for OwnedRouteChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the model network route changed")
    }
}

impl std::error::Error for OwnedRouteChange {}

pub(super) fn is_owned_route_error(error: &std::io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|source| source.downcast_ref::<OwnedRouteChange>().is_some())
}

/// A complete SSE event ends with a blank line. Holding only the unfinished suffix means a
/// route-change marker cannot be swallowed by a half-written upstream JSON event in Vibe.
fn complete_sse_event(bytes: &[u8]) -> Option<usize> {
    let mut previous_line_end = false;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' => {
                index += if bytes.get(index + 1) == Some(&b'\n') {
                    2
                } else {
                    1
                };
                if previous_line_end {
                    return Some(index);
                }
                previous_line_end = true;
            }
            b'\n' => {
                index += 1;
                if previous_line_end {
                    return Some(index);
                }
                previous_line_end = true;
            }
            _ => {
                index += 1;
                previous_line_end = false;
            }
        }
    }
    None
}

/// A model response may use SSE field syntax, but the relay owns its event namespace and
/// validation markers. A reserved upstream event ends the stream with a distinct protocol error;
/// ordinary complete frames stay byte for byte intact, including IDs and provider event names.
fn upstream_sse_event_allowed(event: &[u8], at_stream_start: bool) -> bool {
    let mut event_name: Option<&[u8]> = None;
    let mut rest = event;
    let mut first = true;
    while !rest.is_empty() {
        let end = rest
            .iter()
            .position(|byte| *byte == b'\r' || *byte == b'\n')
            .unwrap_or(rest.len());
        let mut line = &rest[..end];
        if first && at_stream_start {
            line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
        }
        first = false;
        rest = if end == rest.len() {
            &[]
        } else if rest[end] == b'\r' && rest.get(end + 1) == Some(&b'\n') {
            &rest[end + 2..]
        } else {
            &rest[end + 1..]
        };
        let (field, value) = match line.iter().position(|byte| *byte == b':') {
            Some(colon) => (&line[..colon], &line[colon + 1..]),
            None => (line, &[][..]),
        };
        let value = value.strip_prefix(b" ").unwrap_or(value);
        if field == b"event" {
            // SSE field names are case-sensitive and the final event field wins.
            // Only one leading space after ':' is removed by the SSE grammar.
            event_name = Some(value);
        }
    }
    !event_name.is_some_and(|name| {
        name.len() >= b"vibe_work_".len()
            && name[..b"vibe_work_".len()].eq_ignore_ascii_case(b"vibe_work_")
    })
}

fn owned_marker(kind: &str, code: &str, session: Option<&str>) -> axum::body::Bytes {
    let data = crate::receipt::issue_receipt(kind, session)
        .map_or_else(|| code.to_owned(), |receipt| format!("{code}:{receipt}"));
    axum::body::Bytes::from(format!("event: {kind}\ndata: \"{data}\"\n\n"))
}

fn upstream_protocol_chunk(session: Option<&str>) -> axum::body::Bytes {
    owned_marker("vibe_work_upstream_protocol", "p", session)
}

fn route_change_chunk(
    sse: bool,
    session: Option<&str>,
) -> Result<axum::body::Bytes, std::io::Error> {
    if sse {
        Ok(owned_marker("vibe_work_route_changed", "r", session))
    } else {
        Err(std::io::Error::other(OwnedRouteChange))
    }
}

fn frame_limit_chunk(
    owned: bool,
    session: Option<&str>,
) -> Result<axum::body::Bytes, std::io::Error> {
    if owned {
        Ok(owned_marker("vibe_work_upstream_too_large", "s", session))
    } else {
        Err(std::io::Error::other(
            "upstream SSE event exceeds relay limit",
        ))
    }
}

fn pending_tail(
    pending: Vec<u8>,
    error: Option<std::io::Error>,
    sse: bool,
    session: Option<&str>,
    at_stream_start: bool,
) -> (
    Option<Result<axum::body::Bytes, std::io::Error>>,
    Option<std::io::Error>,
    bool,
) {
    if sse && !upstream_sse_event_allowed(&pending, at_stream_start) {
        return (Some(Ok(upstream_protocol_chunk(session))), None, true);
    }
    let done = error.is_none();
    (Some(Ok(axum::body::Bytes::from(pending))), error, done)
}

fn owned_sse(response: &reqwest::Response, lease: Option<&SendLease>) -> bool {
    lease.is_some_and(|lease| lease.slot_guard.is_some()) && is_sse(response)
}

pub(super) fn is_sse(response: &reqwest::Response) -> bool {
    response.status().is_success()
        && response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().starts_with("text/event-stream"))
}

fn route_revoked(lease: Option<&SendLease>) -> bool {
    lease.is_some_and(|lease| {
        lease.route.changed.has_changed().unwrap_or(true) || !*lease.route.changed.borrow()
    })
}

enum NextPart {
    RouteChanged,
    Bytes(Option<Result<axum::body::Bytes, std::io::Error>>),
}

async fn next_part(
    stream: &mut (impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Unpin),
    lease: Option<&mut SendLease>,
    queued: &mut Option<axum::body::Bytes>,
    idle_limit: Option<Duration>,
) -> NextPart {
    if let Some(bytes) = queued.take() {
        return NextPart::Bytes(Some(Ok(bytes)));
    }
    if let Some(lease) = lease {
        tokio::select! {
            biased;
            _ = lease.route.changed.changed() => NextPart::RouteChanged,
            next = next_byte(stream, idle_limit) => NextPart::Bytes(next),
        }
    } else {
        NextPart::Bytes(next_byte(stream, idle_limit).await)
    }
}

#[cfg(test)]
pub(super) fn guarded_stream(
    response: reqwest::Response,
    lease: Option<SendLease>,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send {
    guarded_stream_with_idle(response, lease, None)
}

/// Attachment idle time is measured from the last upstream byte, including incomplete SSE
/// frames, rather than from the last complete event forwarded to Vibe.
pub(super) fn guarded_stream_with_idle(
    response: reqwest::Response,
    lease: Option<SendLease>,
    idle_limit: Option<Duration>,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send {
    guarded_stream_with_coding(response, lease, idle_limit, Coding::Identity)
}

pub(super) fn guarded_stream_with_coding(
    response: reqwest::Response,
    lease: Option<SendLease>,
    idle_limit: Option<Duration>,
    coding: Coding,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send {
    guarded_stream_with_coding_for_session(response, lease, idle_limit, coding, None)
}

#[expect(
    clippy::too_many_lines,
    reason = "the bounded SSE parser and route lease form one state machine"
)]
pub(super) fn guarded_stream_with_coding_for_session(
    response: reqwest::Response,
    lease: Option<SendLease>,
    idle_limit: Option<Duration>,
    coding: Coding,
    session: Option<String>,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send {
    let owned = owned_sse(&response, lease.as_ref());
    let sse = is_sse(&response);
    let compressed_sse = sse && coding.encoded();
    let session = std::sync::Arc::new(session);
    futures_util::stream::unfold(
        (
            body_stream(response, coding),
            lease,
            Vec::new(),
            0_usize,
            None::<axum::body::Bytes>,
            None,
            false,
            false,
            true,
        ),
        move |(
            mut stream,
            mut lease,
            mut pending,
            mut scan_from,
            mut queued,
            terminal,
            done,
            mut trailing_cr,
            at_stream_start,
        )| {
            let session = std::sync::Arc::clone(&session);
            async move {
                if done {
                    return None;
                }
                if let Some(error) = terminal {
                    return Some((
                        Err(error),
                        (stream, None, Vec::new(), 0, None, None, true, false, false),
                    ));
                }
                loop {
                    // Revocation must win even when another complete event is already buffered.
                    if route_revoked(lease.as_ref()) {
                        return Some((
                            route_change_chunk(owned, session.as_ref().as_deref()),
                            (stream, None, Vec::new(), 0, None, None, true, false, false),
                        ));
                    }
                    // A blank line ending in CR is complete immediately. If its LF arrives
                    // in the next chunk, forward that LF as the continuation of CRLF, without
                    // treating it as the start of another event.
                    if sse && trailing_cr && !pending.is_empty() {
                        trailing_cr = false;
                        if pending[0] == b'\n' {
                            pending.remove(0);
                            return Some((
                                Ok(axum::body::Bytes::from_static(b"\n")),
                                (
                                    stream,
                                    lease,
                                    pending,
                                    0,
                                    queued,
                                    None,
                                    false,
                                    false,
                                    at_stream_start,
                                ),
                            ));
                        }
                    }
                    if sse
                        && let Some(end) =
                            complete_sse_event(&pending[scan_from..]).map(|end| end + scan_from)
                    {
                        let rest = pending.split_off(end);
                        let complete = std::mem::replace(&mut pending, rest);
                        if upstream_sse_event_allowed(&complete, at_stream_start) {
                            let trailing_cr = complete.last() == Some(&b'\r');
                            return Some((
                                Ok(axum::body::Bytes::from(complete)),
                                (
                                    stream,
                                    lease,
                                    pending,
                                    0,
                                    queued,
                                    None,
                                    false,
                                    trailing_cr,
                                    false,
                                ),
                            ));
                        }
                        return Some((
                            Ok(upstream_protocol_chunk(session.as_ref().as_deref())),
                            (stream, None, Vec::new(), 0, None, None, true, false, false),
                        ));
                    }
                    if sse && pending.len() >= MAX_PENDING_SSE {
                        return Some((
                            if compressed_sse && !owned {
                                Ok(upstream_protocol_chunk(session.as_ref().as_deref()))
                            } else {
                                frame_limit_chunk(owned, session.as_ref().as_deref())
                            },
                            (stream, None, Vec::new(), 0, None, None, true, false, false),
                        ));
                    }
                    let next = match next_part(&mut stream, lease.as_mut(), &mut queued, idle_limit)
                        .await
                    {
                        NextPart::RouteChanged => {
                            return Some((
                                route_change_chunk(owned, session.as_ref().as_deref()),
                                (stream, None, Vec::new(), 0, None, None, true, false, false),
                            ));
                        }
                        NextPart::Bytes(next) => next,
                    };
                    // An observed route change is our close even if the old tunnel's read error
                    // and watch notification became ready together.
                    if route_revoked(lease.as_ref()) {
                        return Some((
                            route_change_chunk(owned, session.as_ref().as_deref()),
                            (stream, None, Vec::new(), 0, None, None, true, false, false),
                        ));
                    }
                    match next {
                        Some(Ok(bytes)) if sse => {
                            scan_from = pending.len().saturating_sub(3);
                            let take = bytes.len().min(MAX_PENDING_SSE - pending.len());
                            pending.extend_from_slice(&bytes[..take]);
                            if take < bytes.len() {
                                queued = Some(bytes.slice(take..));
                            }
                        }
                        Some(Ok(bytes)) => {
                            return Some((
                                Ok(bytes),
                                (
                                    stream,
                                    lease,
                                    pending,
                                    scan_from,
                                    queued,
                                    None,
                                    false,
                                    false,
                                    at_stream_start,
                                ),
                            ));
                        }
                        Some(Err(error)) if !pending.is_empty() => {
                            if compressed_sse {
                                return Some((
                                    Ok(upstream_protocol_chunk(session.as_ref().as_deref())),
                                    (stream, None, Vec::new(), 0, None, None, true, false, false),
                                ));
                            }
                            let (chunk, terminal, done) = pending_tail(
                                pending,
                                Some(error),
                                sse,
                                session.as_ref().as_deref(),
                                at_stream_start,
                            );
                            return chunk.map(|chunk| {
                                (
                                    chunk,
                                    (
                                        stream,
                                        None,
                                        Vec::new(),
                                        0,
                                        None,
                                        terminal,
                                        done,
                                        false,
                                        false,
                                    ),
                                )
                            });
                        }
                        Some(Err(error)) => {
                            if compressed_sse {
                                return Some((
                                    Ok(upstream_protocol_chunk(session.as_ref().as_deref())),
                                    (stream, None, Vec::new(), 0, None, None, true, false, false),
                                ));
                            }
                            return Some((
                                Err(error),
                                (stream, None, Vec::new(), 0, None, None, true, false, false),
                            ));
                        }
                        None if !pending.is_empty() => {
                            let (chunk, _, done) = pending_tail(
                                pending,
                                None,
                                sse,
                                session.as_ref().as_deref(),
                                at_stream_start,
                            );
                            return chunk.map(|chunk| {
                                (
                                    chunk,
                                    (stream, None, Vec::new(), 0, None, None, done, false, false),
                                )
                            });
                        }
                        None => return None,
                    }
                }
            }
        },
    )
}

async fn next_byte(
    stream: &mut (impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Unpin),
    idle_limit: Option<Duration>,
) -> Option<Result<axum::body::Bytes, std::io::Error>> {
    match idle_limit {
        Some(limit) => match tokio::time::timeout(limit, stream.next()).await {
            Ok(next) => next,
            Err(_) => Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "attachment model response stopped producing bytes",
            ))),
        },
        None => stream.next().await,
    }
}

#[cfg(test)]
#[path = "server_stream_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "server_stream_marker_tests.rs"]
mod marker_tests;
