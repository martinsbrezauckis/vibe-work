//! Proxy lookup preserves the selected protocol and original forward URL.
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
