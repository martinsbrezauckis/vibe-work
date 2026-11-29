//! Serving one listener of the [`crate::NetGuard`]: the accept loop and one connection (request head, canary,
//! decision, connect, relay). A CONNECT tunnel is one checked target by nature; a plain request goes through
//! `forward` (one checked target per client connection).
//!
//! Public targets use the selected proxy; the automatic relay may use PAC for checked local targets.
//! Local WebSocket handshakes require a matching absolute `Origin` inside the tunnel (`ws_origin`).
//!
//! Depends on: tokio, `guard` (shared state, scope), `decide`, `head`, `forward`, `upstream`, `ws_origin`. Called by:
//! `guard`.
//! Refusals precede upstream connections; the semaphore caps connections, and heads have [`HEAD_LIMIT`].

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

use crate::decide::decide_for;
use crate::guard::{CANARY_SUFFIX, Inner, LOOPBACK_CANARY_PATH, ListenerScope, Who};
use crate::head::{self, Target};

#[path = "serve_tunnel.rs"]
mod tunnel_relay;
use tunnel_relay::relay_tunnel;
#[cfg(feature = "proxy-transports")]
#[path = "serve_system_error.rs"]
mod system_error;
#[cfg(feature = "proxy-transports")]
use system_error::{answer_lookup_failure, answer_system_error};

const HEAD_LIMIT: Duration = Duration::from_secs(15);
const CONNECT_LIMIT: Duration = Duration::from_secs(10);

pub(crate) fn accept_loop(
    inner: Arc<Inner>,
    listener: TcpListener,
    who: Who,
    credential: Arc<crate::credential::Credential>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        // Dropping the accept task aborts every accepted connection, including pending heads and tunnels.
        let mut connections = JoinSet::new();
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                _ = connections.join_next(), if !connections.is_empty() => continue,
            };
            let Ok((stream, _)) = accepted else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let (inner, who) = (inner.clone(), who.clone());
            let mut enabled = inner.enabled.subscribe();
            let credential = credential.clone();
            connections.spawn(async move {
                tokio::select! {
                    biased;
                    _ = enabled.changed() => {},
                    () = serve_one(inner, stream, who, &credential) => {},
                }
            });
        }
    })
}

/// Sends the existing plain refusal or unreachable page without reflecting raw HTML.
pub(crate) async fn answer(stream: &mut TcpStream, status: &str, body: &str) {
    // the page title is what the Browser tab shows as the page's name. A server that did not answer was
    // titled "Blocked by Vibe Work" too, which read as a refusal; it is "Not reachable" now.
    let title = if status.starts_with("502") {
        "Not reachable"
    } else {
        "Blocked by Vibe Work"
    };
    let page = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{title}</title>\
         <p style=\"font:14px system-ui;margin:2em\">{}</p>",
        escape(body)
    );
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        page.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(page.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// The text of the page for an address that did not answer (plain words and what to do).
fn unreachable(bare: &str, port: u16, error: &str) -> String {
    format!(
        "{bare}:{port} did not answer ({error}). If it is your app's server, start it, then reload."
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

async fn connect(addrs: &[SocketAddr]) -> Result<TcpStream, String> {
    let mut last = "no address".to_owned();
    for addr in addrs {
        match tokio::time::timeout(CONNECT_LIMIT, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => return Ok(stream),
            // The kind in plain words ("connection refused"), without the system's error number.
            Ok(Err(e)) => last = e.kind().to_string(),
            Err(_) => "timed out".clone_into(&mut last),
        }
    }
    Err(last)
}

/// A canary request: marks its token and returns the answer text, else `None`.
///
/// The public canary is any request for `<token>.vw-guard.invalid` (only this proxy can answer that name). The
/// loopback canary is a request for THIS listener's own port that arrives in proxy form, for a probe announced now
/// ([`crate::NetGuard::announce_loopback`]): it proves the engine sends loopback traffic through the guard; an
/// unannounced one is no canary and meets the own-port refusal. Sent directly (an engine that bypasses the proxy for loopback),
/// it arrives in origin form and fails to parse (400): nothing is marked.
fn canary(
    inner: &Inner,
    target: &Target,
    stream: &TcpStream,
    bare: &str,
    port: u16,
) -> Option<&'static str> {
    if !inner.canaries.load(std::sync::atomic::Ordering::SeqCst) {
        return None;
    }
    if let Some(token) = bare.strip_suffix(CANARY_SUFFIX) {
        inner.saw(token);
        return Some("Vibe Work network guard: active.");
    }
    if let (Target::Forward { url, .. }, Ok(local)) = (target, stream.local_addr())
        && bare == "127.0.0.1"
        && port == local.port()
        && let Some(token) = url.path().strip_prefix(LOOPBACK_CANARY_PATH)
        && announced(inner, Some(token), port)
    {
        inner.saw(&format!("loopback:{token}"));
        return Some("Vibe Work network guard: loopback active.");
    }
    // An engine that proxies everything through CONNECT (macOS `nw_proxy_config_create_http_connect`) sends no
    // path: a tunnel to this listener's own loopback port proves the same for this listener (one per mount).
    if let (Target::Tunnel { .. }, Ok(local)) = (target, stream.local_addr())
        && bare == "127.0.0.1"
        && port == local.port()
        && announced(inner, None, port)
    {
        inner.saw(&format!("loopback-port:{port}"));
        return Some("Vibe Work network guard: loopback active.");
    }
    None
}

/// True while a probe announced a loopback canary for the listener `port` (`token`: that one probe's), so a page that
/// loads a canary-shaped address at the guard's own port is refused like any request for Vibe Work's own ports.
fn announced(inner: &Inner, token: Option<&str>, port: u16) -> bool {
    crate::guard::lock(&inner.announced)
        .iter()
        .any(|(t, p)| *p == port && token.is_none_or(|token| t == token))
}

/// Answers a canary. A CONNECT name canary (macOS `WebKit` tunnels plain http too) is a real tunnel: the page goes
/// to the request sent through it, else the engine's load fails and it loads the canary again later.
async fn answer_canary(stream: &mut TcpStream, head: &head::Head, bare: &str, text: &str) {
    if matches!(head.target, Target::Tunnel { .. }) && bare.ends_with(CANARY_SUFFIX) {
        if stream
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .is_err()
        {
            return;
        }
        if tokio::time::timeout(HEAD_LIMIT, tunnelled_head(stream, head.rest.clone()))
            .await
            .is_err()
        {
            return;
        }
    }
    answer(stream, "200 OK", text).await;
}

/// Reads (and drops) the head of the request a client sends through a canary tunnel: up to the blank line, at most
/// 16 KiB, `already` being what arrived with the CONNECT.
async fn tunnelled_head(stream: &mut TcpStream, mut already: Vec<u8>) {
    let mut chunk = [0u8; 2048];
    while !already.windows(4).any(|w| w == b"\r\n\r\n") && already.len() < 16 * 1024 {
        match tokio::io::AsyncReadExt::read(stream, &mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => already.extend_from_slice(&chunk[..n]),
        }
    }
}

async fn serve_one(
    inner: Arc<Inner>,
    mut stream: TcpStream,
    who: Who,
    credential: &crate::credential::Credential,
) {
    let Ok(_slot) = inner.slots.clone().try_acquire_owned() else {
        answer(
            &mut stream,
            "503 Service Unavailable",
            "Too many connections.",
        )
        .await;
        return;
    };
    let (raw, rest) = match tokio::time::timeout(HEAD_LIMIT, head::read_raw(&mut stream)).await {
        Ok(Ok(head)) => head,
        Ok(Err(reason)) => {
            answer(&mut stream, "400 Bad Request", &reason).await;
            return;
        }
        Err(_) => return,
    };
    if !credential.accepts(&raw) {
        let _ = stream.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"Vibe Work proxy\"\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n").await;
        let _ = stream.shutdown().await;
        return;
    }
    if !*inner.enabled.borrow() {
        answer(&mut stream, "503 Service Unavailable", "Unlock the vault.").await;
        return;
    }
    let head = match head::parse(&raw) {
        Ok(target) => head::Head { target, rest },
        Err(reason) => {
            answer(&mut stream, "400 Bad Request", &reason).await;
            return;
        }
    };
    #[cfg(feature = "proxy-transports")]
    {
        let scheme = match &head.target {
            Target::Forward { url, .. } => url.scheme(),
            Target::Tunnel { .. } => "https",
            Target::Direct { .. } => "",
        };
        let uses_system = inner
            .upstream
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .uses_system_for(scheme);
        if uses_system && inner.system_client_mode && !inner.native_route_ready() {
            answer_lookup_failure(&mut stream).await;
            return;
        }
        let mut route_changed = inner.system_changed.subscribe();
        route_changed.borrow_and_update();
        tokio::select! {
            _ = route_changed.changed(), if uses_system => {},
            () = serve_target(&inner, stream, &who, &head) => {},
        }
    }
    #[cfg(not(feature = "proxy-transports"))]
    serve_target(&inner, stream, &who, &head).await;
}

async fn serve_target(inner: &Arc<Inner>, mut stream: TcpStream, who: &Who, head: &head::Head) {
    if let Target::Direct { token } = &head.target {
        inner.saw(&format!("direct:{token}"));
        answer(&mut stream, "404 Not Found", "Not a proxy request.").await;
        return;
    }
    let (host, port) = match &head.target {
        Target::Tunnel { host, port } => (host.clone(), *port),
        Target::Direct { .. } => return,
        Target::Forward { url, raw_host, .. } => {
            (raw_host.clone(), url.port_or_known_default().unwrap_or(80))
        }
    };
    let bare = crate::decide::bare_host(&host).to_ascii_lowercase();
    if let Some(text) = canary(inner, &head.target, &stream, &bare, port) {
        answer_canary(&mut stream, head, &bare, text).await;
        return;
    }
    // A plain request's body must have a declared length (one checked target per connection, `forward`).
    let body = match &head.target {
        Target::Forward { headers, .. } => match crate::forward::body_length(headers) {
            Ok(n) => n,
            Err(reason) => {
                answer(&mut stream, "411 Length Required", reason).await;
                return;
            }
        },
        Target::Tunnel { .. } | Target::Direct { .. } => 0,
    };
    #[cfg(feature = "proxy-transports")]
    let upstream = inner
        .upstream
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    #[cfg(feature = "proxy-transports")]
    let system_client = inner.system_client_mode
        && matches!(who, Who::Nobody)
        && upstream.uses_system_for(match &head.target {
            Target::Forward { url, .. } => url.scheme(),
            Target::Tunnel { .. } => "https",
            Target::Direct { .. } => "",
        });
    let scope = ListenerScope {
        inner: inner.clone(),
        who: (*who).clone(),
        #[cfg(feature = "proxy-transports")]
        system_client,
    };
    let decided = Decided {
        connection_key: inner.refusal_key(who),
        browser_addresses: crate::decide::Scope::browser_addresses(&scope),
        inner: inner.as_ref(),
        who,
        #[cfg(not(feature = "proxy-transports"))]
        host: &host,
        bare: &bare,
        port,
        #[cfg(feature = "proxy-transports")]
        upstream,
        #[cfg(feature = "proxy-transports")]
        system_client,
    };
    let (initiator, nested) = match &head.target {
        Target::Forward { headers, .. } => (initiator(headers), nested(headers)),
        Target::Tunnel { .. } => (None, TUNNEL_MAY_BE_FRAME),
        Target::Direct { .. } => (None, false),
    };
    let addrs = match decide_for(
        inner.resolver.as_ref(),
        &scope,
        &host,
        port,
        initiator.as_deref(),
        nested,
        matches!(head.target, Target::Tunnel { .. }) && TUNNEL_IS_TLS,
    )
    .await
    {
        Ok(addrs) => addrs,
        Err(reason) => {
            answer(&mut stream, "403 Forbidden", &decided.refuse(&reason)).await;
            return;
        }
    };
    relay(&decided, stream, head, &addrs, body).await;
}

/// The origin of the document that sent a plain request: its one `Origin` header (not `null`), else the origin of
/// its one `Referer`. The engine writes both; a page can leave them out but cannot name another site there. Several
/// values, or none: unknown.
fn initiator(headers: &[(String, String)]) -> Option<String> {
    let one = |name: &str| {
        let mut values = headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim());
        match (values.next(), values.next()) {
            (Some(value), None) => Some(value),
            _ => None,
        }
    };
    let origin_of = |text: &str| {
        url::Url::parse(text)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .map(|u| u.origin().ascii_serialization())
            .filter(|o| o != "null")
    };
    match one("origin") {
        Some(origin) if origin != "null" => origin_of(origin),
        _ => one("referer").and_then(origin_of),
    }
}

/// True where the browser engine's navigation callback reports a frame's navigation as the page's own, without
/// saying which (Linux `WebKitGTK`: one `decide-policy` callback for the page and every frame; Windows
/// `NavigationStarting` and the macOS main-frame check report only the page). A tunnel shows no `Sec-Fetch-Dest`, so
/// there it is never taken for the page's top-level navigation: it is decided like the page's other requests.
const TUNNEL_MAY_BE_FRAME: bool = cfg!(target_os = "linux");

/// True where the browser engine opens a tunnel (`CONNECT`) only for TLS (HTTPS, secure WebSocket requests): Linux `WebKitGTK`
/// and Windows `WebView2` send plain http as a forward request. macOS `WebKit` (`nw_proxy_config_create_http_connect`)
/// tunnels plain http too, so there a tunnel does not say whether the page speaks TLS.
const TUNNEL_IS_TLS: bool = !cfg!(target_os = "macos");

/// True when the engine marks a plain request as a nested document (a frame's, an embed's): its one `Sec-Fetch-Dest`
/// is present and not `document`. A page cannot write this header; an engine that sends none says nothing.
fn nested(headers: &[(String, String)]) -> bool {
    let mut values = headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("sec-fetch-dest"))
        .map(|(_, v)| v.trim());
    match (values.next(), values.next()) {
        (Some(dest), None) => !dest.eq_ignore_ascii_case("document"),
        (Some(_), Some(_)) => true,
        (None, _) => false,
    }
}

/// A request the policy has judged: who asked, for which host and port.
struct Decided<'a> {
    connection_key: Option<String>,
    browser_addresses: bool,
    inner: &'a Inner,
    who: &'a Who,
    /// The host as the request wrote it (IPv6 in brackets).
    #[cfg(not(feature = "proxy-transports"))]
    host: &'a str,
    /// Lower case, no brackets.
    bare: &'a str,
    port: u16,
    #[cfg(feature = "proxy-transports")]
    upstream: Arc<crate::Upstream>,
    #[cfg(feature = "proxy-transports")]
    system_client: bool,
}

impl Decided<'_> {
    fn connected(&self, addresses: &[SocketAddr]) {
        self.inner.connected(
            self.who,
            self.connection_key.as_deref(),
            self.bare,
            self.port,
            addresses,
        );
    }

    /// Records a refusal and answers its page text.
    fn refuse(&self, reason: &str) -> String {
        // Under the mount it came from (a store's only member; several members: none, see `Inner::refusal_key`),
        // and then under every member that could have sent it.
        let key = self.inner.refusal_key(self.who);
        self.inner
            .record(key.as_deref(), self.bare, self.port, reason);
        if key.is_none()
            && let Who::Store(store, generation) = self.who
            && let Some(context) = self.inner.context.get()
        {
            let members = self.inner.store_members(store, *generation);
            if members.len() > 1 {
                context.refused_unattributed(&members, self.bare, self.port, reason);
            }
        }
        format!("Vibe Work's browser does not open this address: {reason}.")
    }
}

/// The connection for a request the policy allowed: to `addrs`, or for a `public` target through the user's proxy
/// when one applies (the route). Every proxy is asked for a checked address, never the name. The error is the page text
/// of a 502.
#[cfg(not(feature = "proxy-transports"))]
async fn open(
    decided: &Decided<'_>,
    tunnel: bool,
    public: bool,
    addrs: &[SocketAddr],
) -> Result<(crate::stream::Stream, Option<crate::upstream::Route>), String> {
    let (host, bare, port) = (decided.host, decided.bare, decided.port);
    let route = if public {
        decided.inner.upstream_route(tunnel, host, port)
    } else {
        None
    };
    let Some(proxy) = &route else {
        let stream = connect(addrs)
            .await
            .map_err(|e| unreachable(bare, port, &e))?;
        return Ok((Box::new(stream), None));
    };
    let through = if tunnel {
        crate::upstream::tunnel(proxy, addrs).await
    } else {
        crate::upstream::connect(proxy).await
    };
    match through {
        Ok(stream) => Ok((Box::new(stream), route)),
        Err(error) => Err(format!(
            "{bare}:{port} could not be reached through your proxy: {error}."
        )),
    }
}

#[cfg(feature = "proxy-transports")]
fn proxy_routing_url(target: &Target) -> Result<url::Url, String> {
    match target {
        Target::Forward { url, .. } => Ok(url.clone()),
        Target::Tunnel { host, port } => url::Url::parse(&format!("https://{host}:{port}/"))
            .map_err(|_| "The proxy address is not valid.".to_owned()),
        Target::Direct { .. } => Err("The proxy address is not valid.".to_owned()),
    }
}

#[cfg(feature = "proxy-transports")]
fn proxy_system_lookup_url(
    target: &Target,
    detected: Option<crate::connect_protocol::Protocol>,
) -> Result<url::Url, String> {
    if let (Target::Tunnel { host, port }, Some(crate::connect_protocol::Protocol::Http)) =
        (target, detected)
    {
        return url::Url::parse(&format!("http://{host}:{port}/"))
            .map_err(|_| "The proxy address is not valid.".to_owned());
    }
    proxy_routing_url(target)
}

#[cfg(feature = "proxy-transports")]
async fn open(
    decided: &Decided<'_>,
    tunnel: bool,
    public: bool,
    addrs: &[SocketAddr],
    target: &Target,
    detected: Option<crate::connect_protocol::Protocol>,
) -> Result<(crate::stream::Stream, Option<crate::upstream::Route>), (String, &'static str)> {
    if !public && !decided.system_client {
        return connect(addrs)
            .await
            .map(|s| (Box::new(s) as crate::stream::Stream, None))
            .map_err(|e| {
                (
                    unreachable(decided.bare, decided.port, &e),
                    "502 Bad Gateway",
                )
            });
    }
    let url = proxy_routing_url(target).map_err(|e| (e, "502 Bad Gateway"))?;
    let system_url =
        proxy_system_lookup_url(target, detected).map_err(|e| (e, "502 Bad Gateway"))?;
    let opened = tokio::time::timeout(
        Duration::from_secs(45),
        decided
            .upstream
            .open_with_system_url(&url, &system_url, tunnel, addrs),
    )
    .await
    .unwrap_or(Err(crate::upstream::Error::Timeout));
    match opened {
        Ok(connection) => Ok(connection),
        Err(error) => {
            decided.inner.record(
                decided.inner.refusal_key(decided.who).as_deref(),
                decided.bare,
                decided.port,
                error.outcome(),
            );
            let status = match error {
                crate::upstream::Error::Discovery => "490 System Proxy Lookup Failed",
                crate::upstream::Error::ProxyUnreachable => "491 Proxy Unreachable",
                _ => "502 Bad Gateway",
            };
            Err((error.state().to_owned(), status))
        }
    }
}

#[cfg(all(test, feature = "proxy-transports"))]
mod proxy_lookup_tests {
    #![allow(clippy::unwrap_used)]
    use super::{Target, proxy_routing_url, proxy_system_lookup_url};
    use crate::connect_protocol::Protocol;

    #[test]
    fn mac_lookup_uses_detected_protocol_at_standard_and_nonstandard_ports() {
        for (port, detected, expected) in [
            (80, Protocol::Http, "http"),
            (8080, Protocol::Http, "http"),
            (80, Protocol::Https, "https"),
            (443, Protocol::Https, "https"),
        ] {
            let target = Target::Tunnel {
                host: "public.test".into(),
                port,
            };
            assert_eq!(
                proxy_system_lookup_url(&target, Some(detected))
                    .unwrap()
                    .scheme(),
                expected
            );
            assert_eq!(proxy_routing_url(&target).unwrap().scheme(), "https");
        }
        let non_mac = Target::Tunnel {
            host: "public.test".into(),
            port: 80,
        };
        assert_eq!(
            proxy_system_lookup_url(&non_mac, None).unwrap().scheme(),
            "https"
        );
    }

    #[test]
    fn explicit_forward_keeps_its_original_url() {
        let url = url::Url::parse("http://public.test/path?query=1").unwrap();
        let target = Target::Forward {
            raw_host: "public.test".into(),
            url: url.clone(),
            method: "GET".into(),
            version: "HTTP/1.1".into(),
            headers: Vec::new(),
        };
        assert_eq!(
            proxy_system_lookup_url(&target, Some(Protocol::Https)).unwrap(),
            url
        );
        assert_eq!(proxy_routing_url(&target).unwrap(), url);
    }
}

/// Connects a request the policy allowed (to `addrs`, or through the user's proxy for a public target) and relays it.
async fn relay(
    decided: &Decided<'_>,
    mut stream: TcpStream,
    head: &head::Head,
    addrs: &[SocketAddr],
    body: u64,
) {
    let refuse = |reason: &str| decided.refuse(reason);
    let local = addrs.iter().all(|a| a.ip().is_loopback());
    let public = addrs
        .iter()
        .all(|a| crate::ip::classify(a.ip()).is_public());
    // Who may open a WebSocket here: pages on this computer, or (the user's local-network page) that host only.
    #[cfg(feature = "proxy-transports")]
    let system_client = decided.system_client;
    #[cfg(not(feature = "proxy-transports"))]
    let system_client = false;
    let rule = if decided.browser_addresses || system_client {
        None
    } else if local {
        Some(crate::ws_origin::Rule::ThisComputer)
    } else if public {
        None
    } else {
        Some(crate::ws_origin::Rule::Host(decided.bare))
    };
    if let Some(rule) = rule
        && let Target::Forward { headers, .. } = &head.target
        && let Err(reason) = crate::ws_origin::check(headers, rule)
    {
        answer(&mut stream, "403 Forbidden", &refuse(&reason)).await;
        return;
    }
    let tunnel = matches!(head.target, Target::Tunnel { .. });
    #[cfg(feature = "proxy-transports")]
    let inspection = if cfg!(target_os = "macos")
        && public
        && tunnel
        && matches!(decided.who, Who::Store(_, _))
        && decided.upstream.uses_system_for("https")
    {
        match crate::connect_tunnel::inspect(&mut stream, &head.rest, HEAD_LIMIT).await {
            Ok(value) => Some(value),
            Err(()) => return,
        }
    } else {
        None
    };
    #[cfg(feature = "proxy-transports")]
    let acknowledged = inspection.is_some_and(|value| value.acknowledged);
    #[cfg(not(feature = "proxy-transports"))]
    let opened = open(decided, tunnel, public, addrs).await;
    #[cfg(feature = "proxy-transports")]
    let opened = open(
        decided,
        tunnel,
        public,
        addrs,
        &head.target,
        inspection.map(|value| value.protocol),
    )
    .await;
    let (upstream, route) = match opened {
        Ok(open) => open,
        #[cfg(not(feature = "proxy-transports"))]
        Err(text) => {
            answer(&mut stream, "502 Bad Gateway", &text).await;
            return;
        }
        #[cfg(feature = "proxy-transports")]
        Err((text, status)) => {
            if acknowledged {
                return;
            }
            if decided.system_client && (status.starts_with("490") || status.starts_with("491")) {
                answer_system_error(&mut stream, status, &text).await;
            } else {
                answer(&mut stream, "502 Bad Gateway", &text).await;
            }
            return;
        }
    };
    decided.connected(addrs);
    match &head.target {
        Target::Direct { .. } => {}
        Target::Tunnel { .. } => {
            relay_tunnel(
                decided,
                stream,
                upstream,
                head,
                rule,
                #[cfg(feature = "proxy-transports")]
                acknowledged,
            )
            .await;
        }
        Target::Forward { .. } => {
            relay_forward(decided, stream, upstream, head, addrs, route, body).await;
        }
    }
}

async fn relay_forward(
    decided: &Decided<'_>,
    mut stream: TcpStream,
    upstream: crate::stream::Stream,
    head: &head::Head,
    addrs: &[SocketAddr],
    route: Option<crate::upstream::Route>,
    body: u64,
) {
    #[cfg(not(feature = "proxy-transports"))]
    let _ = decided;
    let Target::Forward { headers, .. } = &head.target else {
        return;
    };
    let upgrade = headers
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("upgrade"));
    let request = match forward_head(&head.target, route.as_ref(), addrs) {
        Ok(request) => request,
        Err(reason) => {
            answer(&mut stream, "502 Bad Gateway", &reason).await;
            return;
        }
    };
    crate::forward::exchange(
        stream,
        upstream,
        &request,
        &head.rest,
        body,
        upgrade,
        route.is_some(),
        #[cfg(feature = "proxy-transports")]
        |reason| {
            decided.inner.record(
                decided.inner.refusal_key(decided.who).as_deref(),
                decided.bare,
                decided.port,
                reason,
            );
        },
    )
    .await;
}

/// The HTTP head for a direct or proxied request. Host is retained; every proxy target is a checked address.
fn forward_head(
    target: &Target,
    route: Option<&crate::upstream::Route>,
    addrs: &[SocketAddr],
) -> Result<Vec<u8>, String> {
    let Target::Forward {
        url,
        method,
        version,
        headers,
        ..
    } = target
    else {
        return Err("the guard expected an HTTP request".to_owned());
    };
    let Some(route) = route else {
        return Ok(head::origin_head(method, url, version, headers));
    };
    let to = addrs
        .first()
        .ok_or_else(|| "the guard has no checked address".to_owned())?;
    let url = crate::upstream::to_address(url, *to)?;
    Ok(head::proxy_head(
        method,
        &url,
        version,
        headers,
        route.auth.as_deref(),
    ))
}
