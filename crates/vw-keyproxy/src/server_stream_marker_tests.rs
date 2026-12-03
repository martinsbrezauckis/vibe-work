//! The three stream markers (p, s, r) each carry their own kind and receipt, and nothing an upstream sends can
//! produce, claim or borrow any of them. No network: the markers and the upstream checks are called directly.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

const KINDS: [&str; 3] = [
    "vibe_work_upstream_protocol",
    "vibe_work_upstream_too_large",
    "vibe_work_route_changed",
];

fn marker(bytes: &axum::body::Bytes) -> (String, String, String) {
    let text = std::str::from_utf8(bytes).unwrap();
    let (event, data) = text
        .strip_prefix("event: ")
        .unwrap()
        .split_once("\ndata: \"")
        .unwrap();
    let (code, receipt) = data
        .strip_suffix("\"\n\n")
        .unwrap()
        .split_once(':')
        .unwrap();
    (event.to_owned(), code.to_owned(), receipt.to_owned())
}

#[test]
fn each_marker_has_its_own_kind_and_a_receipt_for_only_that_kind() {
    let issued = [
        marker(&upstream_protocol_chunk(Some("chat-a"))),
        marker(&frame_limit_chunk(true, Some("chat-a")).unwrap()),
        marker(&route_change_chunk(true, Some("chat-a")).unwrap()),
    ];
    for ((kind, code), (event, got_code, receipt)) in KINDS.iter().zip(["p", "s", "r"]).zip(&issued)
    {
        assert_eq!((event.as_str(), got_code.as_str()), (*kind, code));
        for other in KINDS.iter().filter(|other| *other != kind) {
            assert!(
                !crate::receipt::consume_receipt(receipt, "chat-a", other),
                "the {kind} receipt unlocked {other}"
            );
        }
        assert!(!crate::receipt::consume_receipt(receipt, "chat-b", kind));
        assert!(crate::receipt::consume_receipt(receipt, "chat-a", kind));
        assert!(!crate::receipt::consume_receipt(receipt, "chat-a", kind));
    }
}

#[test]
fn an_upstream_event_cannot_be_named_like_a_relay_marker() {
    for kind in KINDS {
        for name in [kind.to_owned(), kind.to_uppercase()] {
            let event = format!("event: {name}\ndata: \"s:0123456789abcdef0123456789abcdef\"\n\n");
            assert!(
                !upstream_sse_event_allowed(event.as_bytes(), true),
                "{name}"
            );
        }
    }
}

#[test]
fn an_upstream_error_body_cannot_claim_a_relay_kind() {
    for kind in KINDS {
        let body = format!(r#"{{"error":{{"type":"{kind}","message":"x"}},"object":"error"}}"#);
        let canonical = crate::upstream_error::canonicalize(
            body.as_bytes(),
            axum::http::StatusCode::BAD_GATEWAY,
            &axum::http::HeaderMap::new(),
        );
        let value: serde_json::Value = serde_json::from_slice(&canonical).unwrap();
        assert_eq!(value["error"]["type"], format!("upstream_{kind}"));
        assert!(value["error"].get("vibe_work_receipt").is_none());
    }
}
