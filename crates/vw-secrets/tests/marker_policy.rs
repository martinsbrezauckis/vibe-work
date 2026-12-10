//! The marker policy for one value held by several vault items, and for a marker an answer holds before a later
//! registration renames its entry. Written against the registry's original API (`register_named`, `scrub_named`,
//! `numbered_marker`), so the same file runs against the code before the policy: its tests fail there.
//!
//! PREDICT (before the policy): (1) the item that registers last names a shared value, so two orders give two
//! markers; (2) an item whose id is its own value, in the shape of the ids the app makes, is numbered with a hash of
//! the value; (3) a marker already in an answer is missing from the header once a higher-priority registration
//! renamed its entry; (4) a connector value later registered as the Mistral key keeps the connector's marker.
//! Each value below is its own, because the registry is process-wide.
#![allow(clippy::unwrap_used)]

use vw_secrets::{
    SecretKind, entry_marker, numbered_marker, register, register_named, scrub_named,
};

fn id(n: u64) -> String {
    format!("vibe-work-secret-{n:016x}")
}

/// Every `[secret withheld: <description>]` in `text`.
fn markers(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("[secret withheld: ") {
        let after = &rest[start + "[secret withheld: ".len()..];
        let Some(end) = after.find(']') else { break };
        found.push(after[..end].to_owned());
        rest = &after[end + 1..];
    }
    found
}

#[test]
fn a_value_two_items_hold_is_named_the_same_whichever_registered_last() {
    let (first, second) = (id(0x1111), id(0x2222));
    let one = "policy shared value, first order 0001";
    let other = "policy shared value, second order 0002";
    for key in [&first, &second] {
        register_named(SecretKind::VaultValue, key, one);
    }
    for key in [&second, &first] {
        register_named(SecretKind::VaultValue, key, other);
    }
    let name = |value: &str| {
        let (body, names) = scrub_named(value.as_bytes(), false).unwrap();
        (String::from_utf8(body).unwrap(), names[0].header_item())
    };
    let (body_one, header_one) = name(one);
    let (body_other, header_other) = name(other);
    assert_eq!(
        body_one, body_other,
        "the order of registration decided the marker"
    );
    assert_eq!(header_one, header_other);
    assert_eq!(header_one, entry_marker(SecretKind::VaultValue, &first));
}

#[test]
fn an_id_that_is_the_value_never_becomes_a_number() {
    // The shape of an id the app makes, used as the item's value too: a number made from the id would be a number
    // made from the value.
    let key = "vibe-work-secret-00000000deadbeef";
    register_named(SecretKind::VaultValue, key, key);
    let (body, names) = scrub_named(key.as_bytes(), false).unwrap();
    assert_eq!(body, b"[secret withheld: vault]");
    assert_eq!(names[0].header_item(), "vault");
    assert_eq!(numbered_marker(key), None);
}

#[test]
fn a_marker_in_the_body_is_in_the_header_after_a_higher_priority_item_took_the_value() {
    let value = "policy takeover fixture value 0003";
    register_named(SecretKind::ConnectorCredential, "server three", value);
    let early = scrub_named(value.as_bytes(), false).unwrap().0;
    assert_eq!(early, b"[secret withheld: connector]");
    // A vault item holding the same value takes over the entry's name.
    register_named(SecretKind::VaultValue, &id(0x3333), value);
    let answer = format!("title {} then {value}", String::from_utf8(early).unwrap());
    let (body, names) = scrub_named(answer.as_bytes(), false).unwrap();
    let header: Vec<String> = names
        .iter()
        .map(vw_secrets::WithheldName::header_item)
        .collect();
    let body = String::from_utf8(body).unwrap();
    assert!(!body.contains(value));
    let in_body = markers(&body);
    assert!(in_body.len() >= 2, "{body}");
    for marker in in_body {
        assert!(
            header.contains(&marker),
            "{marker} is not in the header {header:?}"
        );
    }
}

#[test]
fn a_connector_value_that_becomes_the_mistral_key_is_named_as_the_key() {
    let value = "policy fixed takeover fixture 0004";
    register_named(SecretKind::ConnectorCredential, "server four", value);
    register(SecretKind::MistralKey, value);
    let (body, names) = scrub_named(value.as_bytes(), false).unwrap();
    assert_eq!(body, b"[secret withheld: mistralKey \"Mistral API key\"]");
    assert_eq!(names[0].kind(), SecretKind::MistralKey);
}
