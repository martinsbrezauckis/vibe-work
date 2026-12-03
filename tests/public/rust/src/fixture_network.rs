//! Accepted loopback routes for disposable update fixtures without a key service.
//! Test support only: the production connector guard still checks the accepted snapshot and relay owner.

use std::sync::OnceLock;

fn loopback_channel(channel: &str) -> bool {
    let Ok(url) = url::Url::parse(channel) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip == std::net::Ipv4Addr::LOCALHOST,
        Some(url::Host::Ipv6(ip)) => ip == std::net::Ipv6Addr::LOCALHOST,
        Some(url::Host::Domain(host)) => host == "localhost",
        None => false,
    }
}

/// Supplies the same accepted route the app's key service establishes, exclusively for a local test channel.
/// Keep its owner alive for the binary's lifetime; no product build depends on this fixture crate.
pub fn allow_update_route(channel: &str) {
    assert!(
        loopback_channel(channel),
        "the fixture update channel must be loopback"
    );
    static OWNER: OnceLock<vw_mistral::network::SystemProxy> = OnceLock::new();
    OWNER.get_or_init(|| {
        let settings = vw_mistral::network::NetworkSettings::default()
            .with("NO_PROXY", Some("127.0.0.1,::1,localhost".into()));
        vw_mistral::network::install_for_launch(
            &settings,
            &vw_mistral::network::NetworkSettings::default(),
        );
        vw_mistral::network::authorize_update_route(true);
        vw_mistral::network::set_system_proxy("http://127.0.0.1:9".into())
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_parsed_loopback_http_channels_are_accepted() {
        for channel in [
            "http://127.0.0.1:123/manifest",
            "https://[::1]/manifest",
            "http://localhost/",
        ] {
            assert!(super::loopback_channel(channel), "{channel}");
        }
        for channel in [
            "",
            "not a URL",
            "https://example.test/",
            "http://127.0.0.1.example.test/",
            "http://localhost@example.test/",
            "http://127.0.0.2/",
            "file:///localhost/manifest",
        ] {
            assert!(!super::loopback_channel(channel), "{channel}");
        }
    }

    #[test]
    #[should_panic(expected = "the fixture update channel must be loopback")]
    fn a_remote_channel_cannot_authorize_the_fixture_route() {
        super::allow_update_route("https://example.test/manifest");
    }
}
