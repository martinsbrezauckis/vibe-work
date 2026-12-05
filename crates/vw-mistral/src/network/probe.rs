//! The connection test of Settings: one plain GET, without a key, through the settings being tested.
//!
//! Depends on: reqwest, `client` (`tls_builder`), `network` (the settings). Called by: vw-core-api (`network`).
//! Invariants:
//! - No key and no cookie is sent; the request is a GET of one address the caller names (normally Mistral's
//!   model list, which answers 401 without a key: that answer proves the way through works).
//! - The outcome is a kind and a status, never the text of an error: reqwest's messages repeat the address.
//! - Any HTTP answer from the target counts as reached, except 407 (the proxy wants a sign-in).

use std::error::Error as _;
use std::time::Duration;

use super::NetworkSettings;

/// What the test found out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeKind {
    /// The target answered (the status says what).
    Reached,
    /// The proxy's own address could not be reached (wrong name or port, or it is down).
    ProxyUnreachable,
    /// The proxy answered but refused to pass the request on.
    ProxyRefused,
    /// The system proxy/PAC lookup failed before any proxy was contacted.
    ProxyLookupFailed,
    /// The proxy wants a user name and password (407).
    ProxySignInNeeded,
    /// The connection worked up to the TLS check, which failed: the certificate is not trusted.
    CertificateNotTrusted,
    /// Without a proxy: the target's name could not be found.
    NameNotFound,
    /// Without a proxy: the connection to the target failed.
    ConnectFailed,
    /// No answer in time.
    TimedOut,
    /// Anything else.
    Failed,
}

/// The test's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    /// What happened.
    pub kind: ProbeKind,
    /// The target's HTTP status when it answered.
    pub status: Option<u16>,
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(15);

/// Requests `url` once with a client built from `settings` (no redirects, 15 seconds in all).
pub async fn probe(settings: &NetworkSettings, url: &str) -> Probe {
    probe_with_timeouts(settings, url, CONNECT_TIMEOUT, TOTAL_TIMEOUT).await
}

async fn probe_with_timeouts(
    settings: &NetworkSettings,
    url: &str,
    connect_timeout: Duration,
    total_timeout: Duration,
) -> Probe {
    let built = settings
        .apply(crate::tls_builder())
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(total_timeout)
        .build();
    let Ok(client) = built else {
        return Probe {
            kind: ProbeKind::Failed,
            status: None,
        };
    };
    match client.get(url).send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            Probe {
                kind: if status == 407 {
                    ProbeKind::ProxySignInNeeded
                } else {
                    ProbeKind::Reached
                },
                status: Some(status),
            }
        }
        Err(error) => Probe {
            kind: classify_request_error(&error, proxy_for_request(settings, url)),
            status: None,
        },
    }
}

fn proxy_for_request(settings: &NetworkSettings, url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return settings.has_active_proxy();
    };
    if parsed.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "[::1]")
    }) {
        return false;
    }
    settings.configured_proxy_for_scheme(parsed.scheme())
}

/// The lower-case text of the request's causes. The outer error display includes the requested URL.
fn chain_text(error: &reqwest::Error) -> String {
    let mut text = String::new();
    let mut source = error.source();
    while let Some(inner) = source {
        text.push_str(" | ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text.to_ascii_lowercase()
}

/// Whether this request's own transport error proves it could not connect to a proxy.
/// A configured proxy alone is insufficient because bypasses, TLS errors and refused tunnels differ.
#[must_use]
pub fn proxy_dial_failed(error: &reqwest::Error) -> bool {
    classify_request_error(error, false) == ProbeKind::ProxyUnreachable
}

/// Sorts a failed request into a [`ProbeKind`] (shared with the MCP forwarder, which reports the same causes).
#[must_use]
pub fn classify_request_error(error: &reqwest::Error, via_proxy: bool) -> ProbeKind {
    // A connect that runs out of time through a configured proxy is the proxy not answering. Every other
    // timeout stays a timeout before classifying its cause.
    if error.is_timeout() && !(via_proxy && error.is_connect()) {
        return ProbeKind::TimedOut;
    }
    let text = chain_text(error);
    let has = |needles: &[&str]| needles.iter().any(|n| text.contains(n));
    if text.contains("proxy authorization required") {
        ProbeKind::ProxySignInNeeded
    } else if text.contains("failed to create underlying connection") {
        // hyper-util's tunnel wraps "could not connect to the proxy itself" in a tunnel error: not a refusal.
        ProbeKind::ProxyUnreachable
    } else if has(&["tunnel error"]) {
        ProbeKind::ProxyRefused
    } else if has(&[
        "certificate",
        "unknownissuer",
        "unknown issuer",
        "untrusted",
        "self-signed",
        "self signed",
        "bad issuer",
    ]) {
        ProbeKind::CertificateNotTrusted
    } else if !via_proxy
        && has(&[
            "dns error",
            "failed to lookup",
            "name or service not known",
            "no such host",
            "nodename nor servname",
        ])
    {
        ProbeKind::NameNotFound
    } else if error.is_connect() {
        if via_proxy {
            ProbeKind::ProxyUnreachable
        } else {
            ProbeKind::ConnectFailed
        }
    } else {
        ProbeKind::Failed
    }
}

/// A temporary network-test guard can identify a discovery or upstream connection failure that reqwest reports
/// only as a generic CONNECT failure. The guard's per-test refusal signals are read after the request.
#[must_use]
pub fn classify_guarded_probe(
    probe: Probe,
    proxy_lookup_failed: bool,
    proxy_connect_failed: bool,
) -> Probe {
    let guard_failure = probe.kind == ProbeKind::ProxyRefused
        || (probe.kind == ProbeKind::Reached && matches!(probe.status, Some(490 | 491 | 502)));
    if proxy_lookup_failed && guard_failure {
        Probe {
            kind: ProbeKind::ProxyLookupFailed,
            status: None,
        }
    } else if proxy_connect_failed && guard_failure {
        Probe {
            kind: ProbeKind::ProxyUnreachable,
            status: None,
        }
    } else {
        probe
    }
}

#[cfg(test)]
mod lookup_failure_tests {
    use super::{NetworkSettings, Probe, ProbeKind, classify_guarded_probe, probe};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    #[test]
    fn discovery_and_real_proxy_refusal_have_different_outcomes() {
        let refused = Probe {
            kind: ProbeKind::ProxyRefused,
            status: None,
        };
        assert_eq!(classify_guarded_probe(refused, false, false), refused);
        assert_eq!(
            classify_guarded_probe(refused, true, false),
            Probe {
                kind: ProbeKind::ProxyLookupFailed,
                status: None,
            }
        );
        let unreachable = Probe {
            kind: ProbeKind::ProxyUnreachable,
            status: None,
        };
        assert_eq!(
            classify_guarded_probe(unreachable, true, false),
            unreachable
        );
        let forwarded_http = Probe {
            kind: ProbeKind::Reached,
            status: Some(502),
        };
        assert_eq!(
            classify_guarded_probe(forwarded_http, true, false).kind,
            ProbeKind::ProxyLookupFailed
        );
        assert_eq!(
            classify_guarded_probe(forwarded_http, false, false),
            forwarded_http
        );
        let local_lookup = Probe {
            kind: ProbeKind::Reached,
            status: Some(490),
        };
        assert_eq!(
            classify_guarded_probe(local_lookup, true, false).kind,
            ProbeKind::ProxyLookupFailed
        );
        let local_proxy = Probe {
            kind: ProbeKind::Reached,
            status: Some(491),
        };
        assert_eq!(
            classify_guarded_probe(local_proxy, false, true).kind,
            ProbeKind::ProxyUnreachable
        );
    }

    #[test]
    fn dead_upstream_proxy_and_answered_refusal_have_different_outcomes() {
        let refused = Probe {
            kind: ProbeKind::ProxyRefused,
            status: None,
        };
        assert_eq!(
            classify_guarded_probe(refused, false, true),
            Probe {
                kind: ProbeKind::ProxyUnreachable,
                status: None,
            }
        );
        assert_eq!(classify_guarded_probe(refused, false, false), refused);
        assert_eq!(
            classify_guarded_probe(refused, true, false).kind,
            ProbeKind::ProxyLookupFailed
        );
        let forwarded_502 = Probe {
            kind: ProbeKind::Reached,
            status: Some(502),
        };
        assert_eq!(
            classify_guarded_probe(forwarded_502, false, true).kind,
            ProbeKind::ProxyUnreachable
        );
        let target_503 = Probe {
            kind: ProbeKind::Reached,
            status: Some(503),
        };
        assert_eq!(classify_guarded_probe(target_503, false, true), target_503);
    }

    #[tokio::test]
    async fn real_502_and_503_connect_refusals_stay_refused_without_a_guard_signal() {
        for response_status in [502, 503] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(stream.read_u8().await.unwrap());
                }
                assert!(
                    String::from_utf8_lossy(&head).starts_with("CONNECT allowed.test:443 HTTP/1.1")
                );
                let response =
                    format!("HTTP/1.1 {response_status} Refused\r\nContent-Length: 0\r\n\r\n");
                stream.write_all(response.as_bytes()).await.unwrap();
            });
            let settings =
                NetworkSettings::default().with("HTTPS_PROXY", Some(format!("http://{address}")));
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                probe(&settings, "https://allowed.test/"),
            )
            .await
            .unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(3), server)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.kind, ProbeKind::ProxyRefused);
            assert_eq!(classify_guarded_probe(result, false, false), result);
            assert_eq!(
                classify_guarded_probe(result, true, false).kind,
                ProbeKind::ProxyLookupFailed
            );
        }
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::{NetworkSettings, ProbeKind, probe, probe_with_timeouts, proxy_for_request};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    #[tokio::test]
    async fn configured_address_keeps_its_request_target_without_following_redirects() {
        for path in ["/", "/mcp/sample%2Dvalue?fixture=1"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = async {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(stream.read_u8().await.unwrap());
                }
                let request = String::from_utf8(head).unwrap();
                let mut lines = request.lines();
                assert_eq!(lines.next().unwrap(), format!("GET {path} HTTP/1.1"));
                for line in lines {
                    let line = line.to_ascii_lowercase();
                    assert!(!line.starts_with("authorization:"));
                    assert!(!line.starts_with("cookie:"));
                }
                if path == "/" {
                    stream
                        .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
                        .await
                        .unwrap();
                } else {
                    stream
                        .write_all(
                            b"HTTP/1.1 302 Found\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n",
                        )
                        .await
                        .unwrap();
                }
            };
            let settings = NetworkSettings::default();
            let url = format!("http://{address}{path}#local-fragment");
            let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(probe(&settings, &url), server)
            })
            .await
            .unwrap();
            assert_eq!(result.kind, ProbeKind::Reached);
            assert_eq!(result.status, Some(if path == "/" { 401 } else { 302 }));
        }
    }

    #[tokio::test]
    async fn configured_address_words_do_not_change_a_direct_connection_failure() {
        let settings = NetworkSettings::default();
        for path in ["/mcp", "/mcp/certificate-status"] {
            let address = 'closed_port: {
                for _ in 0..3 {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let address = listener.local_addr().unwrap();
                    // A bound socket can time out on macOS. Close it before testing refusal.
                    drop(listener);
                    // Windows can take about two seconds to refuse a closed loopback port.
                    let connection = tokio::time::timeout(
                        Duration::from_secs(5),
                        tokio::net::TcpStream::connect(address),
                    )
                    .await
                    .expect(
                        "closed loopback port did not refuse the connection within five seconds",
                    );
                    if let Err(error) = connection {
                        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionRefused);
                        break 'closed_port address;
                    }
                    // A listener took the port after it was released. Try a new port.
                }
                panic!("could not find a refused loopback port for {path}");
            };
            let result = probe(&settings, &format!("http://{address}{path}")).await;
            assert_eq!(result.kind, ProbeKind::ConnectFailed, "{path}");
            assert_eq!(result.status, None, "{path}");
        }
    }

    #[tokio::test]
    async fn configured_proxy_connect_timeout_reports_proxy_unreachable() {
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = proxy.local_addr().unwrap();
        let settings =
            NetworkSettings::default().with("HTTPS_PROXY", Some(format!("http://{address}")));
        let result = probe_with_timeouts(
            &settings,
            "https://allowed.test/",
            Duration::from_millis(50),
            Duration::from_secs(2),
        )
        .await;
        assert_eq!(result.kind, ProbeKind::ProxyUnreachable);
    }

    #[tokio::test]
    async fn direct_timeout_without_proxy_stays_timed_out() {
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connect_addr = silent.local_addr().unwrap();
        let direct = NetworkSettings::default();
        let connect_timeout = probe_with_timeouts(
            &direct,
            &format!("https://{connect_addr}/"),
            Duration::from_millis(50),
            Duration::from_secs(2),
        )
        .await;
        assert_eq!(connect_timeout.kind, ProbeKind::TimedOut);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let response_addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 256];
            let _ = stream.read(&mut buf).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
        });
        let response_timeout = probe_with_timeouts(
            &direct,
            &format!("http://{response_addr}/"),
            Duration::from_secs(1),
            Duration::from_millis(80),
        )
        .await;
        assert_eq!(response_timeout.kind, ProbeKind::TimedOut);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_timeout_stays_a_timeout_whatever_the_address_says() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 256];
            let _ = stream.read(&mut buf).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
        });
        let result = probe_with_timeouts(
            &NetworkSettings::default(),
            &format!("http://{address}/untrusted-certificate"),
            Duration::from_secs(1),
            Duration::from_millis(80),
        )
        .await;
        assert_eq!(result.kind, ProbeKind::TimedOut);
        server.await.unwrap();
    }

    #[test]
    fn a_proxy_counts_for_a_request_only_when_it_applies_to_that_address() {
        let https_only =
            NetworkSettings::default().with("HTTPS_PROXY", Some("http://proxy.test:3128".into()));
        assert!(proxy_for_request(&https_only, "https://allowed.test/"));
        assert!(!proxy_for_request(&https_only, "http://allowed.test/"));
        for local in [
            "https://localhost/",
            "https://127.0.0.1:8443/",
            "https://[::1]/",
        ] {
            assert!(!proxy_for_request(&https_only, local), "{local}");
        }
        let all =
            NetworkSettings::default().with("ALL_PROXY", Some("http://proxy.test:3128".into()));
        assert!(proxy_for_request(&all, "http://allowed.test/"));
        assert!(!proxy_for_request(
            &NetworkSettings::default(),
            "https://allowed.test/"
        ));
    }

    #[tokio::test]
    async fn response_timeout_after_proxy_connects_stays_timed_out() {
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = proxy.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = proxy.accept().await.unwrap();
            let mut buf = [0_u8; 256];
            let _ = stream.read(&mut buf).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
        });
        let settings =
            NetworkSettings::default().with("HTTP_PROXY", Some(format!("http://{address}")));
        let result = probe_with_timeouts(
            &settings,
            "http://allowed.test/",
            Duration::from_secs(1),
            Duration::from_millis(80),
        )
        .await;
        assert_eq!(result.kind, ProbeKind::TimedOut);
        server.await.unwrap();
    }
}
