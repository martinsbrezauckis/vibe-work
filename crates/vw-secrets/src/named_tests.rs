//! Synthetic coverage for value-free markers: what a marker holds, what an answer holds after replacement.

use super::*;
use crate::{find, register_named};
use std::time::Duration;

#[test]
fn a_marker_holds_only_the_kind_and_a_stable_number() {
    let value = "fictional ordinary vault value 6150";
    register_named(
        SecretKind::VaultValue,
        "vibe-work-secret-598a90004bace654",
        value,
    );
    let (body, names) = scrub_named(value.as_bytes(), false).unwrap();
    let expected = format!(
        "[secret withheld: {}]",
        entry_marker(SecretKind::VaultValue, "vibe-work-secret-598a90004bace654")
    );
    assert_eq!(body, expected.as_bytes());
    assert_eq!(
        names[0].header_item(),
        entry_marker(SecretKind::VaultValue, "vibe-work-secret-598a90004bace654")
    );
    // The number depends on the key alone: the same in every run and unchanged by a rename of the entry.
    assert_eq!(
        entry_marker(SecretKind::VaultValue, "vibe-work-secret-598a90004bace654"),
        entry_marker(SecretKind::VaultValue, "vibe-work-secret-598a90004bace654")
    );
    assert_ne!(
        entry_marker(SecretKind::VaultValue, "vibe-work-secret-598a90004bace654"),
        entry_marker(SecretKind::VaultValue, "vibe-work-secret-761b42cfff120aac")
    );
    assert!(!expected.contains("6150"));
}

#[test]
fn text_a_user_chose_never_reaches_a_marker() {
    // A value that spells another entry's would-be name no longer matters: names are not used.
    let key = "vibe-work-secret-615020677c616e43";
    register_named(
        SecretKind::VaultValue,
        "vibe-work-secret-8b04d5e3775d298e",
        &format!("vaultValue \"{key}\""),
    );
    let other = "test value for complete marker validation 204";
    register_named(SecretKind::VaultValue, key, other);
    for json in [false, true] {
        let (body, _) = scrub_named(other.as_bytes(), json).unwrap();
        assert!(find(&body).is_none(), "marker bytes must be clear");
    }
    assert!(find(named_marker(other).as_bytes()).is_none());
}

#[test]
fn a_later_replacement_is_checked_with_its_surrounding_text() {
    const OTHER: &str = "fixture content for surrounding text 492";
    let marker = format!(
        "[secret withheld: {}]",
        entry_marker(SecretKind::VaultValue, "vibe-work-secret-1df58c153521a39c")
    );
    register_named(
        SecretKind::VaultValue,
        "vibe-work-secret-667969cc6bf16b0c",
        &format!("prefix492 {marker}"),
    );
    register_named(
        SecretKind::VaultValue,
        "vibe-work-secret-1df58c153521a39c",
        OTHER,
    );
    let (body, _) = scrub_named(format!("prefix492 {OTHER}").as_bytes(), false).unwrap();
    assert!(
        find(&body).is_none(),
        "rewritten bytes must be checked together"
    );
}

#[test]
fn a_title_marker_that_collides_with_a_value_becomes_an_ellipsis() {
    let value = "fictional title fixture value 7";
    register_named(
        SecretKind::VaultValue,
        "vibe-work-secret-f44d5283be042cc5",
        value,
    );
    let marker = format!(
        "[secret withheld: {}]",
        entry_marker(SecretKind::VaultValue, "vibe-work-secret-f44d5283be042cc5")
    );
    register_named(
        SecretKind::VaultValue,
        "vibe-work-secret-35466d8db65db089",
        &marker,
    );
    assert_eq!(named_marker(value), "\u{2026}");
}

#[test]
fn fixed_names_are_app_constants_and_unkeyed_entries_name_their_kind() {
    let key = "fictional mistral fixture key 8";
    register_named(SecretKind::MistralKey, "ignored", key);
    let (body, _) = scrub_named(key.as_bytes(), false).unwrap();
    assert_eq!(body, b"[secret withheld: mistralKey \"Mistral API key\"]");
    let plain = "fictional unkeyed vault fixture 9";
    crate::register(SecretKind::VaultValue, plain);
    let (body, _) = scrub_named(plain.as_bytes(), false).unwrap();
    assert_eq!(body, b"[secret withheld: vaultValue]");
}

#[test]
fn the_answer_is_the_same_on_every_read() {
    let value = "fictional repeated read fixture 31";
    register_named(
        SecretKind::VaultValue,
        "vibe-work-secret-c16a5320fa475530",
        value,
    );
    let first = scrub_named(value.as_bytes(), true).unwrap().0;
    for _ in 0..3 {
        assert_eq!(scrub_named(value.as_bytes(), true).unwrap().0, first);
    }
}

/// The second re-review's fixture: a name that is a double percent encoding of another value never matters.
#[test]
fn double_percent_encoded_value_in_an_entry_key_is_opaque() {
    let value = "QwErTy!9";
    let encoded = value.bytes().fold(String::new(), |mut out, byte| {
        out.push_str("%25");
        out.push_str(&hex::encode([byte]));
        out
    });
    register_named(SecretKind::VaultValue, "source", value);
    let disclosed = "separate fixture value 87324";
    register_named(SecretKind::VaultValue, &encoded, disclosed);
    for json in [false, true] {
        let (body, names) = scrub_named(disclosed.as_bytes(), json).unwrap();
        let text = std::str::from_utf8(&body).unwrap();
        // The key is not a random id, so the entry is shown as the bare kind.
        assert_eq!(text, "[secret withheld: vault]");
        assert!(find(&body).is_none());
        assert!(!names[0].header_item().contains('%'));
    }
}

#[test]
fn a_connector_credential_is_the_bare_kind_and_a_vault_entry_keeps_its_number() {
    let value = "fictional connector credential 6120";
    register_named(SecretKind::ConnectorCredential, "server-name-6120", value);
    let (body, _) = scrub_named(value.as_bytes(), false).unwrap();
    assert_eq!(body, b"[secret withheld: connector]");
    // The same value stored in the vault later is named by its entry, not by the server.
    register_named(
        SecretKind::VaultValue,
        "vibe-work-secret-cfa258af990f9cb1",
        value,
    );
    let (body, _) = scrub_named(value.as_bytes(), false).unwrap();
    let expected = format!(
        "[secret withheld: {}]",
        entry_marker(SecretKind::VaultValue, "vibe-work-secret-cfa258af990f9cb1")
    );
    assert_eq!(body, expected.as_bytes());
    // A connector name that equals a value of another entry does not turn into a hash of that value.
    let secret = "fictional hashed candidate 6121";
    register_named(
        SecretKind::ConnectorCredential,
        secret,
        "fictional other credential 6122",
    );
    let (body, _) = scrub_named(b"fictional other credential 6122", false).unwrap();
    assert_eq!(body, b"[secret withheld: connector]");
}

#[test]
fn an_imported_id_is_never_numbered_whatever_its_shape() {
    // A low-entropy value used as the item id: a number derived from the id would be a hash of the value.
    for value in ["hunter2hunter2", "zebra9zebra9zebra9zebra9"] {
        register_named(SecretKind::VaultValue, value, value);
        let (body, names) = scrub_named(value.as_bytes(), false).unwrap();
        assert_eq!(body, b"[secret withheld: vault]", "{value}");
        assert_eq!(names[0].header_item(), "vault");
        assert_eq!(numbered_marker(value), None);
    }
    // Shape alone proves nothing: only the ids Vibe Work generates are numbered.
    for id in [
        "hunter2hunter2hunter2",
        "00000000-0000-0000-0000-000000000000",
        "5f0a2c3e-1b2d-4e6f-8a9b-0c1d2e3f4a5b",
        "MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U",
        "password123",
        "vibe-work-secret-hunter2hunter2",
        "vibe-work-secret-0123456789abcdeg",
        "vibe-work-secret-0123456789abcdef0",
    ] {
        assert!(!is_own_id(id), "{id}");
        assert_eq!(numbered_marker(id), None, "{id}");
    }
    for id in [
        "vibe-work-secret-0123456789abcdef",
        "vibe-work-login-fedcba9876543210",
    ] {
        assert!(is_own_id(id), "{id}");
        assert_eq!(
            numbered_marker(id),
            Some(entry_marker(SecretKind::VaultValue, id))
        );
    }
}

fn late() -> Instant {
    Instant::now() + crate::VISIBILITY_FRESH + Duration::from_secs(1)
}

/// The app cannot see another Vault client make an item user-only, so a visibility observed long ago names no number.
#[test]
fn a_visibility_observed_long_ago_names_no_number() {
    let key = "vibe-work-secret-7a7a7a7a7a7a7a01";
    let value = "fictional freshness fixture value 0001";
    register_named(SecretKind::VaultValue, key, value);
    let describe_at = |now: Instant| {
        let entries = registry().read().unwrap();
        let entry = entries
            .iter()
            .find(|entry| entry.raw.as_slice() == value.as_bytes())
            .unwrap();
        description_with(entry, &entries, Some(now))
    };
    assert_eq!(
        describe_at(Instant::now()),
        entry_marker(SecretKind::VaultValue, key)
    );
    assert_eq!(describe_at(late()), "vault");
    // Observed again (an unlock, a scan, a read of the list): fresh again.
    register_named(SecretKind::VaultValue, key, value);
    assert_eq!(
        describe_at(Instant::now() + Duration::from_secs(1)),
        entry_marker(SecretKind::VaultValue, key)
    );
}

#[test]
fn a_number_given_while_the_visibility_was_fresh_still_reaches_the_header_afterwards() {
    let key = "vibe-work-secret-7a7a7a7a7a7a7a02";
    let value = "fictional freshness fixture value 0002";
    register_named(SecretKind::VaultValue, key, value);
    let number = entry_marker(SecretKind::VaultValue, key);
    let given = format!("[secret withheld: {number}]");
    let answer = format!("title {given}, value {value}");
    let (body, names) = scrub_named_at(answer.as_bytes(), false, late()).unwrap();
    let items: Vec<String> = names.iter().map(WithheldName::header_item).collect();
    // The earlier number stays named, and the occurrence found now carries the bare marker.
    assert!(items.contains(&number), "{items:?}");
    assert!(items.contains(&"vault".to_owned()), "{items:?}");
    let body = String::from_utf8(body).unwrap();
    assert!(!body.contains(value) && body.contains(&given), "{body}");
}
