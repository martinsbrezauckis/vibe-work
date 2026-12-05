//! Local model transport failures and one bounded retry after a connection failure.
//! Called by the model forwarder after admission; only received upstream HTTP statuses retain
//! Mistral's retry behavior. Relay answers use the normal one-use error receipt constructor.

use super::Shared;
use super::forward::{error_for_session, route_unreachable_for_session, timed_out};
use super::model_route::{SendError, SendLease};
use super::sentences;
use crate::key::KeyState;
use crate::routes::{RouteSpec, Upstream};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use std::error::Error as _;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tracing::warn;
use vw_mistral::network::{ProbeKind, classify_request_error};
use zeroize::Zeroizing;

const RETRY_BUDGET: Duration = Duration::from_secs(14);
const CHAT_RETRY_BUDGET: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cause {
    SettingsRejected,
    ManualInvalid,
    LookupFailed,
    ProxyUnreachable,
    ProxyRouteFailed,
    UpstreamUnreachable,
    RequestInterrupted,
}

impl Cause {
    fn name(self) -> &'static str {
        match self {
            Self::SettingsRejected => "network_settings_rejected",
            Self::ManualInvalid => "manual_proxy_invalid",
            Self::LookupFailed => "proxy_lookup_failed",
            Self::ProxyUnreachable => "proxy_unreachable",
            Self::ProxyRouteFailed => "proxy_route_failed",
            Self::UpstreamUnreachable => "upstream_unreachable",
            Self::RequestInterrupted => "request_interrupted",
        }
    }
}

fn cause(error: &reqwest::Error, via_proxy: bool) -> Cause {
    let mut source = error.source();
    while let Some(inner) = source {
        if inner
            .to_string()
            .contains("saved Network settings were rejected")
        {
            return Cause::SettingsRejected;
        }
        if inner.to_string().contains("manual proxy is not valid") {
            return Cause::ManualInvalid;
        }
        if inner
            .to_string()
            .contains("system proxy route is not ready")
        {
            return Cause::ProxyRouteFailed;
        }
        if inner.to_string().contains("system proxy owner has stopped") {
            return Cause::ProxyUnreachable;
        }
        source = inner.source();
    }
    // A failed read or request body after connecting does not diagnose a connection failure.
    if !error.is_connect() {
        return Cause::RequestInterrupted;
    }
    // hyper-util discards a CONNECT refusal's numeric status and body before reqwest reports it.
    // Keep the diagnosis broad: the guard's lookup and an upstream proxy refusal look identical here.
    if error.is_connect() && format!("{error:?}").contains("TunnelUnsuccessful") {
        return Cause::ProxyRouteFailed;
    }
    match classify_request_error(error, via_proxy) {
        ProbeKind::ProxyLookupFailed => Cause::LookupFailed,
        ProbeKind::ProxyUnreachable => Cause::ProxyUnreachable,
        ProbeKind::ProxyRefused => Cause::ProxyRouteFailed,
        ProbeKind::TimedOut if via_proxy => Cause::ProxyUnreachable,
        _ => Cause::UpstreamUnreachable,
    }
}

fn retryable(first: &reqwest::Error, first_cause: Cause, empty_get: bool) -> bool {
    (empty_get || first.is_connect())
        && !matches!(
            first_cause,
            Cause::SettingsRejected | Cause::ManualInvalid | Cause::LookupFailed
        )
}

fn answer_cause(cause: Cause, session: Option<&str>) -> Response {
    // Each sentence is the window's sentence for the same kind (`sentences.rs`): one text per cause.
    let (kind, message) = match cause {
        Cause::SettingsRejected => (
            "vibe_work_network_settings_rejected",
            sentences::NETWORK_SETTINGS_REJECTED,
        ),
        Cause::ManualInvalid => (
            "vibe_work_manual_proxy_invalid",
            sentences::MANUAL_PROXY_INVALID,
        ),
        Cause::LookupFailed => (
            "vibe_work_proxy_lookup_failed",
            sentences::PROXY_LOOKUP_FAILED,
        ),
        Cause::ProxyUnreachable => (
            vw_mistral::network::PROXY_UNREACHABLE_CODE,
            sentences::PROXY_UNREACHABLE,
        ),
        Cause::ProxyRouteFailed => (
            "vibe_work_proxy_route_failed",
            sentences::PROXY_ROUTE_FAILED,
        ),
        Cause::UpstreamUnreachable => (
            "vibe_work_upstream_unreachable",
            sentences::UPSTREAM_UNREACHABLE,
        ),
        Cause::RequestInterrupted => (
            "vibe_work_request_interrupted",
            sentences::REQUEST_INTERRUPTED,
        ),
    };
    error_for_session(StatusCode::UNPROCESSABLE_ENTITY, kind, message, session)
}

fn boxed_cause(cause: Cause, session: Option<&str>) -> Box<Response> {
    Box::new(answer_cause(cause, session))
}

fn timed_out_waiting_for_response(session: Option<&str>) -> Response {
    error_for_session(
        StatusCode::UNPROCESSABLE_ENTITY,
        "vibe_work_model_timeout",
        vw_vocabulary::texts::MODEL_RESPONSE_TIMED_OUT,
        session,
    )
}

fn admit_send(session: Option<&str>) -> Result<(), Box<Response>> {
    if vw_mistral::network::key_traffic_rejected() {
        Err(boxed_cause(Cause::SettingsRejected, session))
    } else {
        Ok(())
    }
}

/// The forwarder's admitted request. The pooled sender owns its route lease and slot; this
/// wrapper only decides whether a transport failure permits one safe replay.
pub(super) struct SendRequest<'a> {
    pub shared: &'a Shared,
    pub method: Method,
    pub url: String,
    pub headers: reqwest::header::HeaderMap,
    pub body: reqwest::Body,
    pub pooled_model: bool,
    pub empty_get: bool,
    pub via_proxy: bool,
    pub template: &'static str,
    pub session: Option<&'a str>,
    pub captured_key: Arc<Zeroizing<String>>,
    #[cfg(test)]
    pub before_retry: Option<Box<dyn FnOnce() + Send>>,
}

type Sent = (reqwest::Response, Option<SendLease>);
type SentResult = Result<Sent, Box<Response>>;

pub(super) fn upstream_url(
    shared: &Shared,
    route: &RouteSpec,
    parts: &axum::http::request::Parts,
) -> String {
    let base = match route.upstream {
        Upstream::Api => &shared.config.upstreams.api,
        Upstream::Console => &shared.config.upstreams.console,
        Upstream::Chat => &shared.config.upstreams.chat,
    };
    let path = parts.uri.path();
    let rest = path.strip_prefix(route.strip).unwrap_or(path);
    let query = parts
        .uri
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    format!("{base}{rest}{query}")
}

async fn send_once(
    shared: &Shared,
    method: Method,
    url: &str,
    headers: reqwest::header::HeaderMap,
    body: reqwest::Body,
    pooled_model: bool,
) -> Result<Sent, SendError> {
    let guard = shared.config.model_route_diagnostics.as_ref();
    let since = guard.map(vw_netguard::NetGuard::last_seq);
    let sent = if pooled_model {
        shared
            .model_sender
            .send(method, url.to_owned(), headers, body)
            .await
    } else {
        let (client, _) = shared.client.model_client()?;
        client
            .request(method, url)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map(|response| (response, None))
            .map_err(SendError::Request)
    };
    if let (Err(SendError::Request(error)), Some(guard), Some(since)) = (&sent, guard, since)
        && relay_lookup_failed(guard, since, url, error)
    {
        return Err(SendError::Lookup);
    }
    sent
}

fn relay_lookup_failed(
    guard: &vw_netguard::NetGuard,
    since: u64,
    url: &str,
    error: &reqwest::Error,
) -> bool {
    if !error.is_connect() || !format!("{error:?}").contains("TunnelUnsuccessful") {
        return false;
    }
    let Ok(target) = reqwest::Url::parse(url) else {
        return false;
    };
    let (Some(host), Some(port)) = (target.host_str(), target.port_or_known_default()) else {
        return false;
    };
    let host = host.trim_matches(['[', ']']);
    let mut refusals = guard
        .refusals_since(since)
        .into_iter()
        .filter(|refusal| refusal.host.eq_ignore_ascii_case(host) && refusal.port == port)
        .peekable();
    // CONNECT itself discards the status and detail. Preserve the established broad reason when
    // this guard has no matching evidence, or matching attempts disagree about the failure.
    refusals.peek().is_some()
        && refusals
            .all(|refusal| refusal.reason == vw_netguard::upstream::Error::Discovery.outcome())
}

fn client_build_failed(template: &str, session: Option<&str>) -> Response {
    warn!(
        template,
        cause = "client_build_failed",
        "model proxy: local client could not be built"
    );
    answer_cause(Cause::UpstreamUnreachable, session)
}

impl SendRequest<'_> {
    fn admit_captured_key(
        shared: &Shared,
        captured_key: &Arc<Zeroizing<String>>,
        session: Option<&str>,
        deadline: bool,
    ) -> Result<(), Box<Response>> {
        let message = match shared.key.current() {
            KeyState::Ready(key) if Arc::ptr_eq(&key, captured_key) => return Ok(()),
            KeyState::Ready(_) | KeyState::Missing(_) => sentences::KEY_UNAVAILABLE,
        };
        shared.stats.no_key.fetch_add(1, Ordering::Relaxed);
        Err(Box::new(error_for_session(
            if deadline {
                StatusCode::UNPROCESSABLE_ENTITY
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            },
            "vibe_work_key_unavailable",
            message,
            session,
        )))
    }

    fn replay_body(&self) -> Option<Vec<u8>> {
        self.body
            .as_bytes()
            .map(ToOwned::to_owned)
            .or_else(|| self.empty_get.then(Vec::new))
    }

    /// Attachment and compaction deadlines retain their existing end-to-end bound and refusal.
    pub async fn with_deadline(
        self,
        deadline: tokio::time::Instant,
        compaction: bool,
    ) -> SentResult {
        admit_send(self.session)?;
        Self::admit_captured_key(self.shared, &self.captured_key, self.session, true)?;
        let sent = send_once(
            self.shared,
            self.method,
            &self.url,
            self.headers,
            self.body,
            self.pooled_model,
        );
        match tokio::time::timeout_at(deadline, sent).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(SendError::Route)) => Err(Box::new(route_unreachable_for_session(self.session))),
            Ok(Err(SendError::Lookup)) => Err(boxed_cause(Cause::LookupFailed, self.session)),
            Ok(Err(SendError::Request(error))) if !error.is_connect() => {
                Err(boxed_cause(Cause::RequestInterrupted, self.session))
            }
            Ok(Err(_)) => Err(Box::new(error_for_session(
                StatusCode::UNPROCESSABLE_ENTITY,
                "vibe_work_attachment_upstream_unreachable",
                sentences::ATTACHMENT_UPSTREAM_UNREACHABLE,
                self.session,
            ))),
            Err(_) => Err(Box::new(timed_out(compaction, self.session))),
        }
    }

    /// Replays a buffered body only after a connection failure, or an unframed HTTP/1.x GET
    /// after any transport failure. Chat response headers have a two-minute budget; discovery
    /// keeps its existing bound. Both sends share that budget. HTTP 5xx retains Vibe's retry policy.
    pub async fn bounded(self) -> SentResult {
        admit_send(self.session)?;
        Self::admit_captured_key(self.shared, &self.captured_key, self.session, false)?;
        let budget = if self.template == "/v1/chat/completions" {
            CHAT_RETRY_BUDGET
        } else {
            RETRY_BUDGET
        };
        let retry_body = self.replay_body();
        let started = tokio::time::Instant::now();
        let first = send_once(
            self.shared,
            self.method.clone(),
            &self.url,
            self.headers.clone(),
            self.body,
            self.pooled_model,
        );
        let first = match tokio::time::timeout_at(started + budget, first).await {
            Ok(Ok(response)) => return Ok(response),
            Ok(Err(SendError::Route)) => {
                return Err(Box::new(route_unreachable_for_session(self.session)));
            }
            Ok(Err(SendError::Lookup)) => {
                return Err(boxed_cause(Cause::LookupFailed, self.session));
            }
            Ok(Err(SendError::Build(_))) => {
                return Err(Box::new(client_build_failed(self.template, self.session)));
            }
            Ok(Err(SendError::Request(error))) => error,
            Err(_) => {
                warn!(
                    template = self.template,
                    "model proxy: upstream send timed out"
                );
                return Err(Box::new(timed_out_waiting_for_response(self.session)));
            }
        };
        let first_cause = cause(&first, self.via_proxy);
        if retryable(&first, first_cause, self.empty_get)
            && started.elapsed() < budget
            && let Some(body) = retry_body
        {
            #[cfg(test)]
            if let Some(before_retry) = self.before_retry {
                before_retry();
            }
            admit_send(self.session)?;
            Self::admit_captured_key(self.shared, &self.captured_key, self.session, false)?;
            let retry = send_once(
                self.shared,
                self.method,
                &self.url,
                self.headers,
                reqwest::Body::from(body),
                self.pooled_model,
            );
            match tokio::time::timeout_at(started + budget, retry).await {
                Ok(Ok(response)) => return Ok(response),
                Ok(Err(SendError::Route)) => {
                    return Err(Box::new(route_unreachable_for_session(self.session)));
                }
                Ok(Err(SendError::Lookup)) => {
                    return Err(boxed_cause(Cause::LookupFailed, self.session));
                }
                Ok(Err(SendError::Build(_))) => {
                    return Err(Box::new(client_build_failed(self.template, self.session)));
                }
                Ok(Err(SendError::Request(second))) => {
                    let second_cause = cause(&second, self.via_proxy);
                    warn!(
                        template = self.template,
                        cause = second_cause.name(),
                        "model proxy: upstream unreachable after retry"
                    );
                    return Err(boxed_cause(second_cause, self.session));
                }
                Err(_) => {
                    warn!(
                        template = self.template,
                        "model proxy: upstream retry timed out"
                    );
                    return Err(Box::new(timed_out_waiting_for_response(self.session)));
                }
            }
        }
        warn!(
            template = self.template,
            cause = first_cause.name(),
            "model proxy: upstream unreachable"
        );
        Err(boxed_cause(first_cause, self.session))
    }
}

#[cfg(test)]
#[path = "server_transport_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "server_wording_tests.rs"]
mod wording_tests;
