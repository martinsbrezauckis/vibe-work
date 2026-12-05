//! Per-request model proxy admission, key wait, forwarding and bounded response streaming.
//! Uses the server's shared state and existing route/body policies; called by its Axum fallback.
//! Admission order, deadlines and credential handling are unchanged; upstream errors are
//! canonicalized and relay error claims carry a one-use receipt.
use self::headers::response_headers;
use super::Shared;
use super::compression::{Coding, valid_stream_type};
use super::model_route::SendLease;
use super::resume::admit as resume_admission;
use super::stream::{
    guarded_stream_with_coding, guarded_stream_with_coding_for_session, guarded_stream_with_idle,
    is_owned_route_error, is_sse,
};
use crate::compaction::{MAX_CHAT_BODY, prepare};
use crate::key::{KeyNeed, KeyState};
use crate::limits::{RateLimits, now_ms};
use crate::mcp::MCP_PREFIX;
use crate::routes::{RouteSpec, match_route};
use crate::upstream_error;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{
    ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderName,
    HeaderValue, TRANSFER_ENCODING,
};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tracing::{debug, warn};
use zeroize::Zeroizing;

pub(super) fn model_post(route: &RouteSpec, streamed_chat: bool) -> bool {
    route.template == "/v1/chat/completions" && streamed_chat
}
/// Route revocation is deterministic for this request. A 422 keeps the pinned Vibe runtime
/// from retrying the same POST while preserving the existing typed relay error family.
#[cfg(test)]
pub(super) fn route_unreachable() -> Response {
    route_unreachable_for_session(None)
}

pub(super) fn route_unreachable_for_session(session: Option<&str>) -> Response {
    error_for_session(
        StatusCode::UNPROCESSABLE_ENTITY,
        "vibe_work_upstream_unreachable",
        super::sentences::UPSTREAM_UNREACHABLE,
        session,
    )
}
fn route_changed_after_response(session: Option<&str>) -> Response {
    error_for_session(
        StatusCode::UNPROCESSABLE_ENTITY,
        "vibe_work_route_changed",
        super::sentences::ROUTE_CHANGED,
        session,
    )
}
fn upstream_stream_protocol_error(session: Option<&str>) -> Response {
    error_for_session(
        StatusCode::UNPROCESSABLE_ENTITY,
        "vibe_work_upstream_protocol",
        super::sentences::UPSTREAM_PROTOCOL,
        session,
    )
}
fn rejected_network_settings(session: Option<&str>) -> Response {
    error_for_session(
        StatusCode::UNPROCESSABLE_ENTITY,
        "vibe_work_network_settings_rejected",
        super::sentences::NETWORK_SETTINGS_REJECTED,
        session,
    )
}
pub(crate) fn error(status: StatusCode, kind: &str, message: &str) -> Response {
    error_for_session(status, kind, message, None)
}
pub(crate) fn error_for_session(
    status: StatusCode,
    kind: &str,
    message: &str,
    session: Option<&str>,
) -> Response {
    let mut body =
        serde_json::json!({"error": {"type": kind, "message": message}, "object": "error"});
    if let Some(id) = crate::receipt::issue_receipt(kind, session) {
        body["error"]["vibe_work_receipt"] = serde_json::Value::String(id);
    }
    (
        status,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

enum ErrorReadFailure {
    TooLarge,
    Route,
    TimedOut,
    Failed,
}

/// Error bodies are capped before parsing or decoding.
async fn read_upstream_error(
    response: reqwest::Response,
    lease: Option<SendLease>,
    deadline: Option<tokio::time::Instant>,
    idle_limit: std::time::Duration,
) -> Result<Vec<u8>, ErrorReadFailure> {
    let mut stream = Box::pin(guarded_stream_with_coding(
        response,
        lease,
        None,
        Coding::Identity,
    ));
    let mut body = Vec::new();
    loop {
        let next = if let Some(deadline) = deadline {
            tokio::time::timeout_at(deadline, stream.next())
                .await
                .map_err(|_| ErrorReadFailure::TimedOut)?
        } else {
            tokio::time::timeout(idle_limit, stream.next())
                .await
                .map_err(|_| ErrorReadFailure::TimedOut)?
        };
        let Some(chunk) = next else {
            return Ok(body);
        };
        let chunk = chunk.map_err(|error| {
            if is_owned_route_error(&error) {
                ErrorReadFailure::Route
            } else {
                ErrorReadFailure::Failed
            }
        })?;
        if chunk.len() > upstream_error::MAX_ERROR_BODY.saturating_sub(body.len()) {
            return Err(ErrorReadFailure::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
}

pub(super) async fn relay_upstream_error(
    mut out: axum::http::response::Builder,
    response: reqwest::Response,
    lease: Option<SendLease>,
    deadline: Option<tokio::time::Instant>,
    idle_limit: std::time::Duration,
    session: Option<&str>,
) -> Response {
    let status = response.status();
    let headers = response.headers().clone();
    let body = match read_upstream_error(response, lease, deadline, idle_limit).await {
        Ok(bytes) => upstream_error::canonicalize(&bytes, status, &headers),
        Err(ErrorReadFailure::TooLarge) => upstream_error::fallback(status),
        Err(ErrorReadFailure::Route) => return route_changed_after_response(session),
        Err(ErrorReadFailure::TimedOut) if deadline.is_some() => {
            return compaction_timeout(session);
        }
        Err(ErrorReadFailure::TimedOut | ErrorReadFailure::Failed) => {
            return error_for_session(
                if deadline.is_some() {
                    StatusCode::UNPROCESSABLE_ENTITY
                } else {
                    StatusCode::BAD_GATEWAY
                },
                "vibe_work_response_interrupted",
                super::sentences::RESPONSE_INTERRUPTED,
                session,
            );
        }
    };
    if let Some(headers) = out.headers_mut() {
        headers.remove(CONTENT_ENCODING);
        headers.remove(CONTENT_LENGTH);
        headers.remove(TRANSFER_ENCODING);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(CONTENT_LENGTH, HeaderValue::from(body.len()));
    }
    out.body(Body::from(body))
        .unwrap_or_else(|_| unreachable!())
}
#[path = "server_forward_headers.rs"]
mod headers;
#[cfg(test)]
#[path = "server_forward_tests.rs"]
mod tests;
/// The 422 keeps Vibe's retry policy from repeating a slow compaction for several minutes.
fn compaction_timeout(session: Option<&str>) -> Response {
    error_for_session(
        StatusCode::UNPROCESSABLE_ENTITY,
        "vibe_work_compaction_timeout",
        super::sentences::COMPACTION_TIMEOUT,
        session,
    )
}
fn attachment_timeout(session: Option<&str>) -> Response {
    error_for_session(
        StatusCode::UNPROCESSABLE_ENTITY,
        "vibe_work_attachment_timeout",
        super::sentences::ATTACHMENT_TIMEOUT,
        session,
    )
}
/// A refusal decided before anything is forwarded (small, so `Result`s stay cheap).
struct Refusal {
    status: StatusCode,
    kind: &'static str,
    message: &'static str,
}
fn refuse(status: StatusCode, kind: &'static str, message: &'static str) -> Refusal {
    Refusal {
        status,
        kind,
        message,
    }
}

/// Headers never copied in either direction (RFC 9110 §7.6.1 hop-by-hop, plus our own rules).
fn dropped(name: &HeaderName, request: bool) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    ) || (request
        && matches!(
            name.as_str(),
            "host" | "authorization" | "cookie" | "x-api-key"
        ))
}

/// Steps 1 and 2: the current token and an allowlisted endpoint.
fn admit(
    shared: &Shared,
    parts: &axum::http::request::Parts,
) -> Result<&'static RouteSpec, Refusal> {
    if !crate::bearer::token(&parts.headers).is_some_and(|t| shared.tokens.accepts(t)) {
        shared.stats.bad_token.fetch_add(1, Ordering::Relaxed);
        warn!(method = %parts.method, "model proxy: refused a request without the current token");
        return Err(refuse(
            StatusCode::UNAUTHORIZED,
            "vibe_work_proxy_token",
            super::sentences::PROXY_TOKEN,
        ));
    }
    let path = parts.uri.path();
    match_route(&parts.method, path).ok_or_else(|| {
        shared.stats.bad_path.fetch_add(1, Ordering::Relaxed);
        warn!(method = %parts.method, path, "model proxy: refused a path not on the allowlist");
        refuse(
            StatusCode::FORBIDDEN,
            "vibe_work_proxy_path",
            super::sentences::PROXY_PATH,
        )
    })
}

fn stopping(shared: &Shared) -> Refusal {
    shared.stats.stopping.fetch_add(1, Ordering::Relaxed);
    refuse(
        StatusCode::UNPROCESSABLE_ENTITY,
        "vibe_work_proxy_stopping",
        super::sentences::PROXY_STOPPING,
    )
}

/// Keeps the live count balanced when an HTTP client drops its request during the key wait.
struct KeyWait(Arc<super::ProxyStats>);

impl Drop for KeyWait {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Step 3: the key as a sensitive `Authorization` value, waiting for it when needed.
///
/// `wait` false (startup discovery): one snapshot of the key decides, never a wait and never the owner's
/// hook. Vibe fetches the catalog when a chat starts and gives it 30 s; held for a key, it outlasted the chat start (a
/// new chat with the vault locked or no key timed out and stuck). The 503 instead makes Vibe start the chat without
/// connectors, and it caches only a successful catalog, so the next chat after an unlock loads them. One snapshot, not
/// a check before a wait: a vault that locks between the two can no longer send the catalog into the wait.
async fn authorization(
    shared: &Shared,
    wait: bool,
) -> Result<(HeaderValue, Arc<Zeroizing<String>>), Refusal> {
    let mut stopping_rx = shared.stopping.clone();
    if *stopping_rx.borrow() {
        return Err(stopping(shared));
    }
    let unavailable = |_: KeyNeed| {
        shared.stats.no_key.fetch_add(1, Ordering::Relaxed);
        refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "vibe_work_key_unavailable",
            super::sentences::KEY_UNAVAILABLE,
        )
    };
    let key = if wait {
        let stats = Arc::clone(&shared.stats);
        let hook = Arc::clone(&shared.config.on_wait);
        let mut waiting = None;
        tokio::select! {
            biased;
            _ = stopping_rx.wait_for(|stopping| *stopping) => return Err(stopping(shared)),
            result = shared.key.wait_ready(shared.config.key_wait, |need| {
                stats.waiting.fetch_add(1, Ordering::Relaxed);
                waiting = Some(KeyWait(Arc::clone(&stats)));
                stats.waited.fetch_add(1, Ordering::Relaxed);
                hook(need);
            }) => result.map_err(unavailable)?,
        }
    } else {
        match shared.key.current() {
            KeyState::Ready(key) => key,
            KeyState::Missing(need) => return Err(unavailable(need)),
        }
    };
    if *stopping_rx.borrow() {
        return Err(stopping(shared));
    }
    let value = zeroize::Zeroizing::new(format!("Bearer {}", key.as_str()));
    let mut auth = HeaderValue::from_str(&value).map_err(|_| {
        refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "vibe_work_key_unavailable",
            super::sentences::KEY_UNAVAILABLE,
        )
    })?;
    auth.set_sensitive(true);
    Ok((auth, key))
}

struct PreparedBody {
    identity: Option<(Option<String>, Option<String>)>,
    body: reqwest::Body,
    deadline: Option<tokio::time::Instant>,
    compaction: bool,
    /// A side chat request (`ChatShape::side`): its answer's rate limits are not offered.
    side: bool,
    /// Only a streamed chat can carry the typed SSE route-change event after headers.
    streamed_chat: bool,
    rewritten_len: Option<usize>,
}

pub(super) fn timed_out(compaction: bool, session: Option<&str>) -> Response {
    if compaction {
        compaction_timeout(session)
    } else {
        attachment_timeout(session)
    }
}

enum BodyReadFailure {
    TooLarge,
    Interrupted,
}
/// Read just enough to identify a Vibe compaction. Other routes keep their existing body rule.
async fn prepared_body(
    shared: &Shared,
    route: &RouteSpec,
    parts: &axum::http::request::Parts,
    body: Body,
    arrived: tokio::time::Instant,
) -> Result<PreparedBody, Box<Response>> {
    // Vibe's compaction purpose is in JSON; bound the read before inspecting it. Agent calls
    // remain byte-for-byte unchanged after this step.
    if route.template == "/v1/chat/completions" {
        if parts
            .headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok())
            .is_some_and(|n| n > MAX_CHAT_BODY)
        {
            return Err(Box::new(error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "vibe_work_chat_too_large",
                super::sentences::CHAT_TOO_LARGE,
            )));
        }
        let read = tokio::time::timeout_at(arrived + shared.config.compaction_deadline, async {
            let mut stream = body.into_data_stream();
            let mut bytes = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|_| BodyReadFailure::Interrupted)?;
                if chunk.len() > MAX_CHAT_BODY.saturating_sub(bytes.len()) {
                    return Err(BodyReadFailure::TooLarge);
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(axum::body::Bytes::from(bytes))
        })
        .await;
        let bytes = match read {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(BodyReadFailure::TooLarge)) => {
                return Err(Box::new(error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "vibe_work_chat_too_large",
                    super::sentences::CHAT_TOO_LARGE,
                )));
            }
            Ok(Err(BodyReadFailure::Interrupted)) => {
                return Err(Box::new(error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "vibe_work_chat_input_interrupted",
                    super::sentences::CHAT_INPUT_INTERRUPTED,
                )));
            }
            Err(_) => {
                return Err(Box::new(error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "vibe_work_local_request_timeout",
                    super::sentences::LOCAL_REQUEST_TIMEOUT,
                )));
            }
        };
        let (rewritten, shape) = prepare(&bytes);
        debug!(
            compaction = shape.compaction,
            images = shape.images,
            attachment_notes = shape.attachment_notes,
            image_url_bytes = shape.image_url_bytes,
            omitted = shape.omitted,
            body_bytes = bytes.len(),
            "model proxy: chat request shape"
        );
        let deadline = if shape.compaction {
            Some(arrived + shared.config.compaction_deadline)
        } else if shape.new_attachment {
            Some(arrived + shared.config.image_deadline)
        } else {
            None
        };
        let rewritten_len = rewritten.as_ref().map(Vec::len);
        let body = rewritten.map_or_else(|| reqwest::Body::from(bytes), reqwest::Body::from);
        Ok(PreparedBody {
            identity: Some((shape.session, shape.input)),
            body,
            deadline,
            compaction: shape.compaction,
            side: shape.side,
            streamed_chat: shape.streamed_chat,
            rewritten_len,
        })
    } else {
        let body = crate::connector_bodies::request_body(
            &shared.aliases,
            &shared.connectable,
            route,
            parts,
            body,
        )
        .await?;
        Ok(PreparedBody {
            identity: None,
            body,
            deadline: None,
            compaction: false,
            side: false,
            streamed_chat: false,
            rewritten_len: None,
        })
    }
}

/// Discovery falls back to local config without a key; an unlock wait only strands startup and cleanup.
fn startup_discovery(route: &RouteSpec) -> bool {
    matches!(
        route.template,
        crate::connectors::BOOTSTRAP_TEMPLATE
            | "/v1/users/me"
            | "/v1/model-catalog"
            | "/v1/billing/subscription"
            | "/v1/billing/budget"
            | "/console/api/vibe/whoami"
            | "/chat/api/v1/code/managed-config"
    )
}

fn forwarding_headers(
    parts: &axum::http::request::Parts,
    route: &RouteSpec,
    auth: HeaderValue,
    rewritten_len: Option<usize>,
) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in &parts.headers {
        if !dropped(name, true) {
            headers.append(name.clone(), value.clone());
        }
    }
    if let Some(len) = rewritten_len {
        headers.insert(
            CONTENT_LENGTH,
            HeaderValue::from_str(&len.to_string()).unwrap_or_else(|_| unreachable!()),
        );
    }
    if route.template == crate::connectors::BOOTSTRAP_TEMPLATE
        || route.template == "/v1/chat/completions"
    {
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    }
    headers.insert(AUTHORIZATION, auth);
    headers
}

pub(super) async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let arrived = tokio::time::Instant::now();
    let (parts, body) = request.into_parts();
    // MCP servers use their own route and credentials.
    if parts.uri.path().starts_with(MCP_PREFIX) {
        let tokens = Arc::clone(&shared.tokens);
        let accepts = move |t: &str| tokens.accepts(t);
        let client = shared.client.get();
        return crate::mcp::handle(&client, &shared.config, &accepts, parts, body).await;
    }
    let route = match admit(&shared, &parts) {
        Ok(route) => route,
        Err(r) => return error(r.status, r.kind, r.message),
    };
    // connector calls are checked before the key is used.
    let PreparedBody {
        identity,
        body,
        deadline,
        compaction,
        side,
        streamed_chat,
        rewritten_len,
    } = match prepared_body(&shared, route, &parts, body, arrived).await {
        Ok(prepared) => prepared,
        Err(answer) => return *answer,
    };
    let session = identity
        .as_ref()
        .and_then(|(session, _)| session.as_deref());
    if vw_mistral::network::key_traffic_rejected() {
        return rejected_network_settings(session);
    }
    if let Err(answer) = resume_admission(&shared, identity.as_ref()).await {
        return *answer;
    }
    let (auth, captured_key) = match bounded_authorization(
        &shared,
        !startup_discovery(route),
        deadline,
        compaction,
        session,
    )
    .await
    {
        Ok(auth) => auth,
        Err(answer) => return *answer,
    };
    // Recheck after key waits: a barrier or token rotation can happen while the vault is locked.
    if let Err(r) = admit(&shared, &parts) {
        return error_for_session(r.status, r.kind, r.message, session);
    }
    if let Err(answer) = resume_admission(&shared, identity.as_ref()).await {
        return *answer;
    }
    if vw_mistral::network::key_traffic_rejected() {
        return rejected_network_settings(session);
    }
    // Streamed chat requests ask for identity on both pooled and legacy routes; the relay
    // still decodes a supported upstream coding before checking event provenance.
    let headers = forwarding_headers(&parts, route, auth, rewritten_len);
    // An HTTP/1.x unframed GET has no body and may be replayed after a transport failure.
    let empty_get = parts.method == axum::http::Method::GET
        && matches!(
            parts.version,
            axum::http::Version::HTTP_10 | axum::http::Version::HTTP_11
        )
        && !parts.headers.contains_key(CONTENT_LENGTH)
        && !parts.headers.contains_key(TRANSFER_ENCODING);
    let request = super::transport::SendRequest {
        shared: &shared,
        method: parts.method.clone(),
        url: super::transport::upstream_url(&shared, route, &parts),
        headers,
        body,
        pooled_model: model_post(route, streamed_chat),
        empty_get,
        via_proxy: vw_mistral::network::current().has_active_proxy(),
        template: route.template,
        session,
        captured_key,
        #[cfg(test)]
        before_retry: None,
    };
    let sent = match deadline {
        Some(deadline) => request.with_deadline(deadline, compaction).await,
        None => request.bounded().await,
    };
    let (response, lease) = match sent {
        Ok(sent) => sent,
        Err(answer) => return *answer,
    };
    relay_response(
        &shared,
        route,
        response,
        lease,
        deadline,
        compaction,
        side,
        streamed_chat,
        session,
    )
    .await
}

async fn bounded_authorization(
    shared: &Shared,
    wait: bool,
    deadline: Option<tokio::time::Instant>,
    compaction: bool,
    session: Option<&str>,
) -> Result<(HeaderValue, Arc<Zeroizing<String>>), Box<Response>> {
    match deadline {
        Some(deadline) => {
            match tokio::time::timeout_at(deadline, authorization(shared, wait)).await {
                Ok(Ok(auth)) => Ok(auth),
                Ok(Err(r)) => Err(Box::new(error_for_session(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    r.kind,
                    r.message,
                    session,
                ))),
                Err(_) => Err(Box::new(timed_out(compaction, session))),
            }
        }
        None => authorization(shared, wait)
            .await
            .map_err(|r| Box::new(error_for_session(r.status, r.kind, r.message, session))),
    }
}

/// Relay a complete compaction answer or stream the ordinary endpoint's answer.
#[expect(
    clippy::too_many_arguments,
    reason = "retains the existing response context"
)]
#[expect(
    clippy::too_many_lines,
    reason = "route, body and header checks share one admission point"
)]
async fn relay_response(
    shared: &Shared,
    route: &RouteSpec,
    response: reqwest::Response,
    mut lease: Option<SendLease>,
    deadline: Option<tokio::time::Instant>,
    compaction: bool,
    side: bool,
    streamed_chat: bool,
    session: Option<&str>,
) -> Response {
    if lease
        .as_mut()
        .is_some_and(|lease| lease.route.changed.has_changed().unwrap_or(true))
    {
        return route_changed_after_response(session);
    }
    shared.stats.forwarded.fetch_add(1, Ordering::Relaxed);
    debug!(
        template = route.template,
        status = response.status().as_u16(),
        "model proxy: forwarded"
    );
    // Only the four rate-limit header names are read (never a body, never other headers). Mistral's limits are per
    // model: a side request's answer (title, classifier, summary) is another model's and keeps the chat's readout.
    if !side && let Some(limits) = RateLimits::from_headers(response.headers(), now_ms()) {
        shared.limits.offer(limits);
    }
    let upstream_status = response.status();
    if upstream_status.is_success() && streamed_chat && !valid_stream_type(response.headers()) {
        return upstream_stream_protocol_error(session);
    }
    if deadline.is_some()
        && (upstream_status == StatusCode::REQUEST_TIMEOUT
            || upstream_status == StatusCode::TOO_MANY_REQUESTS
            || upstream_status.is_server_error())
    {
        let request = if compaction {
            "compaction"
        } else {
            "attachment"
        };
        return error_for_session(
            StatusCode::UNPROCESSABLE_ENTITY,
            "vibe_work_model_upstream_refused",
            &format!(
                "Mistral returned HTTP {} for this {request} request. The turn was stopped; try again later.",
                upstream_status.as_u16()
            ),
            session,
        );
    }
    let out = response_headers(&response, streamed_chat && is_sse(&response));
    if !upstream_status.is_success() {
        return relay_upstream_error(
            out,
            response,
            lease,
            if compaction { deadline } else { None },
            shared.config.image_deadline,
            session,
        )
        .await;
    }
    let Some((coding, decoded_sse)) =
        Coding::checked_stream(response.headers(), is_sse(&response) && streamed_chat)
    else {
        return upstream_stream_protocol_error(session);
    };
    // A nonstreaming compaction can receive headers and then stall in the body. Return only a
    // complete success or an explicit failure, so Vibe can release its session lock.
    if let (true, Some(deadline)) = (compaction, deadline) {
        let reading = response.bytes();
        let read = if let Some(lease) = lease.as_mut() {
            tokio::select! {
                biased;
                _ = lease.route.changed.changed() => return route_changed_after_response(session),
                read = tokio::time::timeout_at(deadline, reading) => read,
            }
        } else {
            tokio::time::timeout_at(deadline, reading).await
        };
        let bytes = match read {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(_)) => {
                return error_for_session(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "vibe_work_response_interrupted",
                    super::sentences::RESPONSE_INTERRUPTED,
                    session,
                );
            }
            Err(_) => return compaction_timeout(session),
        };
        return out
            .body(Body::from(bytes))
            .unwrap_or_else(|_| unreachable!());
    }
    if deadline.is_some() {
        let idle_limit = shared.config.image_deadline;
        let bounded = guarded_stream_with_idle(response, lease, Some(idle_limit));
        return out
            .body(Body::from_stream(bounded))
            .unwrap_or_else(|_| attachment_timeout(session));
    }
    // a successful connector catalog answer is read (bounded) to learn the connector aliases.
    if route.template == crate::connectors::BOOTSTRAP_TEMPLATE
        && response.status().is_success()
        && response
            .content_length()
            .is_none_or(|n| n <= crate::connectors::MAX_CATALOG as u64)
    {
        return crate::connector_bodies::relay_catalog(
            &shared.aliases,
            &shared.connectable,
            out,
            response,
        )
        .await;
    }
    let stream = guarded_stream_with_coding_for_session(
        response,
        lease,
        None,
        if decoded_sse {
            coding
        } else {
            Coding::Identity
        },
        session.map(str::to_owned),
    );
    out.body(Body::from_stream(stream)).unwrap_or_else(|_| {
        error_for_session(
            StatusCode::BAD_GATEWAY,
            "vibe_work_upstream_unreachable",
            super::sentences::UPSTREAM_UNREACHABLE,
            session,
        )
    })
}
