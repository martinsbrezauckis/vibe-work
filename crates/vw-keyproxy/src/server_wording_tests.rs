//! The relay's own wire sentence for each model-route kind is the sentence the window shows for the same kind.
//! The window's lines are read from its source, so the two layers cannot drift apart unnoticed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

const WINDOW_LINES: &str = include_str!("../../../ui/src/state/providerError.ts");

async fn answer(response: Response) -> (String, String) {
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    (
        value["error"]["type"].as_str().unwrap().to_owned(),
        value["error"]["message"].as_str().unwrap().to_owned(),
    )
}

#[test]
fn every_relay_sentence_with_a_window_line_is_that_line() {
    for (kind, sentence) in sentences::ALL {
        assert!(
            sentence.contains("Your saved messages are kept."),
            "{kind} does not say what is kept"
        );
        assert!(
            WINDOW_LINES.contains(&format!("\"{kind}\",\n    \"{sentence}\"")),
            "the window has no line equal to the relay's {kind} sentence"
        );
    }
}

#[tokio::test]
async fn every_transport_cause_answers_with_its_kind_and_sentence() {
    for (cause, kind, sentence) in [
        (
            Cause::SettingsRejected,
            "vibe_work_network_settings_rejected",
            sentences::NETWORK_SETTINGS_REJECTED,
        ),
        (
            Cause::ManualInvalid,
            "vibe_work_manual_proxy_invalid",
            sentences::MANUAL_PROXY_INVALID,
        ),
        (
            Cause::LookupFailed,
            "vibe_work_proxy_lookup_failed",
            sentences::PROXY_LOOKUP_FAILED,
        ),
        (
            Cause::ProxyUnreachable,
            "vibe_work_proxy_unreachable",
            sentences::PROXY_UNREACHABLE,
        ),
        (
            Cause::ProxyRouteFailed,
            "vibe_work_proxy_route_failed",
            sentences::PROXY_ROUTE_FAILED,
        ),
        (
            Cause::UpstreamUnreachable,
            "vibe_work_upstream_unreachable",
            sentences::UPSTREAM_UNREACHABLE,
        ),
    ] {
        let (sent_kind, message) = answer(answer_cause(cause, None)).await;
        assert_eq!(sent_kind, kind);
        assert_eq!(message, sentence, "{kind}");
        assert!(sentences::ALL.contains(&(kind, sentence)), "{kind}");
    }
}

#[tokio::test]
async fn a_revoked_route_before_the_answer_uses_the_same_delivery_neutral_sentence() {
    let (kind, message) = answer(route_unreachable_for_session(None)).await;
    assert_eq!(kind, "vibe_work_upstream_unreachable");
    assert_eq!(message, sentences::UPSTREAM_UNREACHABLE);
}

/// A marker in a stream carries no sentence; the window has one line for each of the two kinds it does not share.
#[test]
fn the_stream_marker_kinds_have_their_window_lines() {
    for (kind, sentence) in [
        (
            "vibe_work_route_changed",
            "The route to Mistral changed while it was answering, so this reply stopped. Your saved messages are kept. Try the turn again. If it keeps happening, check Settings > Network.",
        ),
        (
            "vibe_work_upstream_too_large",
            "Mistral sent part of a reply that is too large for Vibe Work to read, so this reply stopped. Your saved messages are kept. Try the turn again.",
        ),
    ] {
        assert!(
            WINDOW_LINES.contains(&format!("\"{kind}\",\n    \"{sentence}\"")),
            "{kind}"
        );
    }
}

/// The model route also names saved messages; other routes do not claim that the whole operation was unsent.
#[test]
fn the_other_routes_settings_sentence_is_their_own() {
    assert_ne!(
        vw_mistral::network::REJECTED_SETTINGS_REASON,
        sentences::NETWORK_SETTINGS_REJECTED
    );
    assert!(
        vw_mistral::network::REJECTED_SETTINGS_REASON
            .starts_with("Vibe Work could not verify the saved network settings")
    );
    assert!(vw_mistral::network::REJECTED_SETTINGS_REASON.ends_with("then try again."));
}
