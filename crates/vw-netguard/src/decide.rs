//! The egress decision for one request target (`host`, `port`): where the proxy may connect, or why not. Names are
//! resolved HERE, every answer is checked, and the proxy connects to exactly the addresses returned, so a DNS answer
//! cannot change between the check and the connection (DNS rebinding). A PUBLIC target sent on through the user's
//! own proxy (`upstream`) is always asked for the checked address too, so it cannot re-resolve the name into its
//! own private network. The original Host header and TLS server name are retained.
//!
//! Depends on: `ip`, `resolve`. Called by: `serve`.
//! A live browser scope admits public addresses; a target that is (or resolves to) anything else (this computer, the
//! local network, link-local) is admitted only when [`Scope::local_access`] says so (Local Network Access: a public
//! page is asked for first, a page opened on this computer or the local network is not). The proxy still resolves and
//! pins its connection targets.
//! Ordinary shared-listener scope invariants (without browser or host-owned automatic rights):
//! - This computer is reachable only as exactly `127.0.0.1`, `[::1]` or `localhost`, and only when the request's
//!   [`Scope`] allows that port (Private Network Access idea: never Vibe Work's own ports, never
//!   from a page that came from the web, from a session's local page only its own and other sessions' attributed
//!   ports). Every other loopback spelling (`127.0.0.2`, `[::ffff:127.0.0.1]`, names that resolve there) is refused.
//! - A NAME whose answers include anything that is not public is refused (one bad answer refuses the whole name).
//! - `*.localhost` (the app's own origins on Windows: `tauri.localhost`, `ipc.localhost`,...) is refused.
//! - The one exception to "public only": a request from the local-network page the user opened reaches that page's
//!   own host when it is (or resolves to) a private-network or carrier-grade-NAT address
//!   ([`Scope::local_network`]); never loopback, never link-local.
//!
//! The host-owned automatic relay uses [`Scope::system_client_addresses`] to inspect and pin every DNS answer,
//! including local ones, then applies its separate local-access policy. It never grants browser or manual routes
//! those rights.

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::time::Duration;

use crate::ip::{IpClass, classify};
use crate::resolve::Resolve;

/// Longest DNS wait.
pub const RESOLVE_LIMIT: Duration = Duration::from_secs(5);

/// A boxed scope answer.
pub type ScopeFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

/// Who is asking: decides whether a port on this computer may be reached by this request.
pub trait Scope: Send + Sync {
    /// A live browser mount uses the engine's address permissions. Server-side scopes remain restricted.
    fn browser_addresses(&self) -> bool {
        false
    }

    /// A host-owned native automatic route may use checked local addresses for an unconfigured scheme. Browser
    /// and manually configured routes do not inherit this scope.
    fn system_client_addresses(&self) -> bool {
        false
    }

    /// `Ok` when the request may reach `127.0.0.1:<port>`; else the reason.
    fn loopback(&self, port: u16) -> ScopeFuture<'_>;

    /// True when the request comes from the local-network page the USER opened on exactly `host` (lowercase, no
    /// brackets): that host may answer with private-network addresses (never loopback or link-local). Default: no.
    fn local_network(&self, host: &str) -> bool {
        let _ = host;
        false
    }

    /// For a live browser scope ([`Self::browser_addresses`]) or host-owned automatic scope
    /// ([`Self::system_client_addresses`]): `Ok` when this request may reach a non-public target
    /// ([`LocalRequest`]); else the reason. Browser answers may wait for the person; nothing is connected before
    /// the answer. Default: refused.
    fn local_access<'a>(&'a self, request: &'a LocalRequest<'a>) -> ScopeFuture<'a> {
        let _ = request;
        Box::pin(async {
            Err("this page cannot reach this computer or the local network".to_owned())
        })
    }
}

/// A scoped request for a non-public target: this computer, the local network, link-local, or another class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalRequest<'a> {
    /// The most private class among the target's addresses (loopback before everything else).
    pub class: IpClass,
    /// The target port.
    pub port: u16,
    /// The host as requested (lowercase, no brackets).
    pub host: &'a str,
    /// True when one of the target's addresses is one of this computer's own interface addresses ([`crate::own`]):
    /// this computer, reached through an address other than loopback (`class` is then loopback).
    pub own_address: bool,
    /// The requesting document's origin when the request names one (its `Origin` header, else the origin of its
    /// `Referer`): a page cannot write another site's origin there, but may leave both out. `None`: unknown.
    pub initiator: Option<&'a str>,
    /// True when the engine marks the request as a document of a frame or other nested context inside the page (its
    /// `Sec-Fetch-Dest` is present and not `document`), or the request cannot show it is not (a tunnel where the
    /// engine's navigation callback includes frames, `serve`): never the page's own top-level navigation.
    pub nested: bool,
    /// True when the request is known to speak TLS (an HTTPS or secure WebSocket request, which a server that speaks
    /// only plain HTTP cannot answer): a tunnel (`CONNECT`) from an engine that tunnels only TLS. False for a plain
    /// request and for a tunnel that may carry plain http (macOS `WebKit` tunnels every request).
    pub tls: bool,
}

/// The class a [`LocalRequest`] reports for `addrs`: loopback (or unspecified, or one of this computer's own interface
/// addresses: each reaches this computer, whatever its class) before any other non-public class; `None` when every
/// address is public and none is this computer's own.
#[must_use]
pub fn local_class(addrs: &[SocketAddr]) -> Option<IpClass> {
    if addrs.iter().any(|a| crate::own::is_own(a.ip())) {
        return Some(IpClass::Loopback);
    }
    let classes: Vec<IpClass> = addrs.iter().map(|a| classify(a.ip())).collect();
    if classes
        .iter()
        .any(|c| matches!(c, IpClass::Loopback | IpClass::Unspecified))
    {
        return Some(IpClass::Loopback);
    }
    classes.into_iter().find(|c| !c.is_public())
}

/// A scope that never reaches this computer (the shared listener: requests of unknown webviews).
#[derive(Clone, Copy, Debug, Default)]
pub struct NoLoopback;

impl Scope for NoLoopback {
    fn loopback(&self, _port: u16) -> ScopeFuture<'_> {
        Box::pin(async {
            Err("servers on this computer are not reachable from this page".to_owned())
        })
    }
}

/// The host part of a request target, without IPv6 brackets.
#[must_use]
pub fn bare_host(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
}

/// Where to connect for `host:port`, or the refusal text ([`decide_for`] without a known initiator).
///
/// # Errors
/// The reason, as text that names the host and the address class.
pub async fn decide(
    resolver: &dyn Resolve,
    scope: &dyn Scope,
    host: &str,
    port: u16,
) -> Result<Vec<SocketAddr>, String> {
    decide_for(resolver, scope, host, port, None, false, false).await
}

/// Why a request was declined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclinedKind {
    /// The policy refused the target: its address class, port, scope or rule.
    Policy,
    /// The host name has no address: the resolver found none or failed.
    NameNotFound,
    /// The resolver did not answer within [`RESOLVE_LIMIT`].
    NameTimedOut,
}

/// A declined request: the refusal text for the page and the kind of decline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declined {
    /// Why, as text that names the host and the address class.
    pub text: String,
    /// What kind of decline it is.
    pub kind: DeclinedKind,
}

impl From<String> for Declined {
    fn from(text: String) -> Self {
        Self {
            text,
            kind: DeclinedKind::Policy,
        }
    }
}

impl Declined {
    fn timed_out(name: &str) -> Self {
        Self {
            text: format!("{name} did not resolve within 5 s"),
            kind: DeclinedKind::NameTimedOut,
        }
    }

    fn unresolved(name: &str, why: &dyn std::fmt::Display) -> Self {
        Self {
            text: format!("{name} could not be resolved ({why})"),
            kind: DeclinedKind::NameNotFound,
        }
    }

    fn no_address(name: &str) -> Self {
        Self {
            text: format!("{name} has no address"),
            kind: DeclinedKind::NameNotFound,
        }
    }
}

/// [`decide_typed`] with the refusal as text only.
///
/// # Errors
/// The reason, as text that names the host and the address class.
pub async fn decide_for(
    resolver: &dyn Resolve,
    scope: &dyn Scope,
    host: &str,
    port: u16,
    initiator: Option<&str>,
    nested: bool,
    tls: bool,
) -> Result<Vec<SocketAddr>, String> {
    decide_typed(resolver, scope, host, port, initiator, nested, tls)
        .await
        .map_err(|declined| declined.text)
}

/// Where to connect for `host:port` for a request from `initiator` (see [`LocalRequest::initiator`] and
/// [`LocalRequest::nested`]), or why not: the refusal text and its kind.
///
/// # Errors
/// The [`Declined`] reason, as text that names the host and the address class.
pub async fn decide_typed(
    resolver: &dyn Resolve,
    scope: &dyn Scope,
    host: &str,
    port: u16,
    initiator: Option<&str>,
    nested: bool,
    tls: bool,
) -> Result<Vec<SocketAddr>, Declined> {
    let host = bare_host(host);
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if scope.browser_addresses() || scope.system_client_addresses() {
        let addrs = if let Ok(ip) = lower.parse::<IpAddr>() {
            vec![SocketAddr::new(ip, port)]
        } else if lower == "localhost" || lower.ends_with(".localhost") {
            vec![
                SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
            ]
        } else {
            tokio::time::timeout(RESOLVE_LIMIT, resolver.resolve(&lower, port))
                .await
                .map_err(|_| Declined::timed_out(&lower))?
                .map_err(|error| Declined::unresolved(&lower, &error))?
        };
        // Every answer is checked: one non-public answer makes the whole target local (no rebinding around the ask).
        if let Some(class) = local_class(&addrs) {
            let request = LocalRequest {
                class,
                port,
                host: &lower,
                own_address: addrs.iter().any(|a| crate::own::is_own(a.ip())),
                initiator,
                nested,
                tls,
            };
            scope.local_access(&request).await?;
        }
        return Ok(addrs);
    }
    let accepted_loopback = match lower.as_str() {
        "127.0.0.1" => Some(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, port))]),
        "::1" => Some(vec![SocketAddr::from((Ipv6Addr::LOCALHOST, port))]),
        // `localhost.` (a trailing dot) is a different name for the policy: refused like the navigation hook does.
        "localhost" if !host.ends_with('.') => Some(vec![
            SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
        ]),
        _ => None,
    };
    if let Some(addrs) = accepted_loopback {
        scope.loopback(port).await?;
        return Ok(addrs);
    }
    if let Ok(ip) = lower.parse::<IpAddr>() {
        return match classify(ip) {
            IpClass::Public => Ok(vec![SocketAddr::new(ip, port)]),
            IpClass::Private | IpClass::SharedCgnat if scope.local_network(&lower) => {
                Ok(vec![SocketAddr::new(ip, port)])
            }
            IpClass::Loopback => Err(format!(
                "{ip} is not a spelling of this computer that is opened (only 127.0.0.1, [::1] and localhost)"
            )
            .into()),
            class => Err(format!("{ip} is {}", class.describe()).into()),
        };
    }
    if lower == "localhost" || lower.ends_with(".localhost") {
        return Err(format!("{lower} is reserved for this computer").into());
    }
    if lower.is_empty() || lower.len() > 253 {
        return Err("the host name is not valid".to_owned().into());
    }
    let answers = match tokio::time::timeout(RESOLVE_LIMIT, resolver.resolve(&lower, port)).await {
        Ok(Ok(answers)) => answers,
        Ok(Err(error)) => return Err(Declined::unresolved(&lower, &error)),
        Err(_) => return Err(Declined::timed_out(&lower)),
    };
    if answers.is_empty() {
        return Err(Declined::no_address(&lower));
    }
    // The user's own local-network page may resolve to private / carrier-grade-NAT addresses; nothing else may.
    let own_lan = scope.local_network(&lower);
    let acceptable = |class: IpClass| {
        class.is_public() || (own_lan && matches!(class, IpClass::Private | IpClass::SharedCgnat))
    };
    if let Some(bad) = answers.iter().find(|a| !acceptable(classify(a.ip()))) {
        return Err(format!(
            "{lower} resolves to {}, {}",
            bad.ip(),
            classify(bad.ip()).describe()
        )
        .into());
    }
    Ok(answers
        .into_iter()
        .map(|a| SocketAddr::new(a.ip(), port))
        .collect())
}
