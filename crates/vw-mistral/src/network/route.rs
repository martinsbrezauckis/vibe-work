//! The app's proxy route decision and projections for child processes and the checked network guard.
//! Saved addresses and certificate settings stay intact when the person switches proxies off.

use super::{NetworkSettings, with_loopback};
use std::ffi::OsString;

/// The source of a request's proxy settings. A configured proxy still leaves unconfigured schemes to the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyRoute {
    /// A verified app setting disables proxy resolution.
    Direct,
    /// No proxy address claims the scheme; use the existing system route.
    System,
    /// Use the saved address for the requested scheme, then the ordinary system fallback.
    Configured,
    /// A trusted process environment proxy forces routing to stay enabled.
    Environment,
}

impl ProxyRoute {
    /// Whether a trusted environment value locks the Settings switch on.
    #[must_use]
    pub fn forced(self) -> bool {
        matches!(self, Self::Environment)
    }
}

impl NetworkSettings {
    /// Selects the proxy source; pass the trusted process environment before merging it with the saved settings.
    #[must_use]
    pub fn proxy_route(&self, environment: Option<&Self>) -> ProxyRoute {
        if environment.is_some_and(Self::has_proxy) {
            ProxyRoute::Environment
        } else if self.proxy_disabled {
            ProxyRoute::Direct
        } else if self.has_proxy() {
            ProxyRoute::Configured
        } else {
            ProxyRoute::System
        }
    }

    /// Adds proxy environment for the Vibe child. `relay` is only set where the existing owned native relay applies.
    #[must_use]
    pub fn child_proxy_environment(
        &self,
        mut values: Vec<(String, OsString)>,
        relay: Option<&str>,
    ) -> Vec<(String, OsString)> {
        let bypass = match self.proxy_route(None) {
            ProxyRoute::Direct => {
                // The nonempty value wins over Vibe's .env and Python's OS fallback; the saved list stays intact.
                values.retain(|(name, _)| !name.eq_ignore_ascii_case("NO_PROXY"));
                Some("*".to_owned())
            }
            _ => relay.and_then(|endpoint| self.fill_automatic_child_proxy(&mut values, endpoint)),
        };
        if let Some(bypass) = bypass {
            values.push(("NO_PROXY".into(), OsString::from(&bypass)));
            values.push(("no_proxy".into(), OsString::from(bypass)));
        }
        values
    }

    fn fill_automatic_child_proxy(
        &self,
        values: &mut Vec<(String, OsString)>,
        endpoint: &str,
    ) -> Option<String> {
        if self.all_proxy.is_some() {
            return None;
        }
        let previous = values.len();
        for key in ["HTTP_PROXY", "HTTPS_PROXY"] {
            if self.get(key).is_none() {
                values.push((key.to_owned(), OsString::from(endpoint)));
                values.push((key.to_ascii_lowercase(), OsString::from(endpoint)));
            }
        }
        (previous != values.len())
            .then(|| with_loopback(self.no_proxy.as_deref().unwrap_or_default()))
    }

    /// Whether any configured proxy address applies in this mode.
    #[must_use]
    pub fn has_active_proxy(&self) -> bool {
        matches!(self.proxy_route(None), ProxyRoute::Configured)
    }

    /// Whether a configured proxy address is active for this scheme.
    #[must_use]
    pub fn configured_proxy_for_scheme(&self, scheme: &str) -> bool {
        self.has_active_proxy()
            && (self.all_proxy.is_some()
                || match scheme {
                    "http" | "ws" => self.http_proxy.is_some(),
                    "https" | "wss" => self.https_proxy.is_some(),
                    _ => self.has_proxy(),
                })
    }

    /// A key-free Python connection test uses no proxy addresses when the verified active mode is off.
    #[must_use]
    pub fn child_probe_proxy_settings(&self) -> Self {
        if self.proxy_route(None) != ProxyRoute::Direct {
            return self.clone();
        }
        ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"].into_iter().fold(
            self.clone().with("NO_PROXY", Some("*".into())),
            |candidate, key| candidate.with(key, None),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_selection_projects_the_same_setting_for_clients_guards_and_the_child() {
        let initial = NetworkSettings::default();
        let saved = initial
            .clone()
            .with("HTTPS_PROXY", Some("http://saved.invalid:8080".into()))
            .with("NO_PROXY", Some("internal.invalid".into()));
        let environment = initial
            .clone()
            .with("HTTPS_PROXY", Some("http://forced.invalid:8080".into()));
        let off = saved.clone().with_proxy_enabled(false);
        let cases = [
            (&initial, &initial, ProxyRoute::System, None),
            (
                &saved,
                &initial,
                ProxyRoute::Configured,
                saved.https_proxy.as_deref(),
            ),
            (&off, &initial, ProxyRoute::Direct, None),
            (
                &off,
                &environment,
                ProxyRoute::Environment,
                environment.https_proxy.as_deref(),
            ),
        ];
        for (stored, environment, wanted, active_address) in cases {
            assert_eq!(stored.proxy_route(Some(environment)), wanted);
            let effective = NetworkSettings::effective(stored, environment);
            assert_eq!(effective.proxy_enabled(), wanted != ProxyRoute::Direct);
            assert_eq!(
                effective
                    .child_probe_proxy_settings()
                    .https_proxy
                    .as_deref(),
                active_address
            );
            let env = effective.child_proxy_environment(Vec::new(), Some("http://127.0.0.1:10000"));
            let no_proxy = env
                .iter()
                .find(|(name, _)| name == "NO_PROXY")
                .map(|(_, value)| value);
            assert_eq!(
                no_proxy.is_some_and(|value| value == "*"),
                wanted == ProxyRoute::Direct
            );
            #[cfg(feature = "proxy-transports")]
            {
                let target = reqwest::Url::parse("https://destination.invalid/").expect("target");
                let browser = super::super::guard_settings(stored, environment);
                assert_eq!(
                    browser.child_probe_proxy_settings().https_proxy.as_deref(),
                    active_address
                );
                assert_eq!(
                    effective.guard_upstream(true).configured_proxy_for(&target),
                    Ok(active_address.is_some())
                );
                assert_eq!(
                    browser.guard_upstream(true).configured_proxy_for(&target),
                    Ok(active_address.is_some())
                );
            }
        }
        assert_eq!(off.https_proxy, saved.https_proxy);
        assert_eq!(off.no_proxy, saved.no_proxy);
        assert_eq!(off.with_proxy_enabled(true), saved);
    }

    #[tokio::test]
    async fn http_client_goes_through_the_saved_proxy_then_direct_then_back() {
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let origin = TcpListener::bind("127.0.0.1:0").await.expect("origin");
        let origin_addr = origin.local_addr().expect("origin address");
        let proxy = TcpListener::bind("127.0.0.1:0").await.expect("proxy");
        let proxy_addr = proxy.local_addr().expect("proxy address");
        let responder = |listener: TcpListener, count, proxy: bool| {
            tokio::spawn(async move {
                for _ in 0..count {
                    let (mut stream, _) =
                        tokio::time::timeout(Duration::from_secs(8), listener.accept())
                            .await
                            .expect("the chosen endpoint received a connection")
                            .expect("accept");
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        head.push(stream.read_u8().await.expect("HTTP head"));
                    }
                    assert_eq!(head.starts_with(b"GET http://"), proxy);
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await
                        .expect("reply");
                }
            })
        };
        let proxy_task = responder(proxy, 2, true);
        let origin_task = responder(origin, 1, false);
        let settings =
            NetworkSettings::default().with("HTTP_PROXY", Some(format!("http://{proxy_addr}")));
        for enabled in [true, false, true] {
            let mode = settings.clone().with_proxy_enabled(enabled);
            let client = mode
                .apply(crate::tls_builder())
                .resolve("service.invalid", origin_addr)
                .timeout(Duration::from_secs(5))
                .build()
                .expect("client");
            let result = client
                .get(format!(
                    "http://service.invalid:{}/route",
                    origin_addr.port()
                ))
                .send()
                .await
                .expect("loopback request")
                .text()
                .await
                .expect("response");
            assert_eq!(result, "ok");
        }
        proxy_task.await.expect("proxy records two requests");
        origin_task.await.expect("origin records one request");
    }
}
