//! Who names a shared value, and what the app's own text shelters: the parts of the registry that need the caller to
//! say where an item came from (`register_from`) and which ids the app made (`register_app_id`).
//! Each value below is its own, because the registry is process-wide.
#![allow(clippy::unwrap_used)]

use vw_secrets::{
    SecretKind, Source, entry_marker, is_app_id, numbered_marker, register_app_id, register_from,
    scrub_named,
};

fn id(n: u64) -> String {
    format!("vibe-work-secret-{n:016x}")
}

fn held(key: &str, app_made: bool, visible: bool) -> Source<'_> {
    Source {
        kind: SecretKind::VaultValue,
        key,
        app_made,
        visible,
    }
}

fn header_of(value: &str) -> String {
    scrub_named(value.as_bytes(), false).unwrap().1[0].header_item()
}

#[test]
fn a_shared_value_is_never_named_after_an_item_kept_for_the_user_only() {
    let (hidden, shown) = (id(0x0a0a), id(0x0b0b));
    for (value, order) in [
        (
            "sources hidden first value 0001",
            [(&hidden, false), (&shown, true)],
        ),
        (
            "sources hidden last value 0002",
            [(&shown, true), (&hidden, false)],
        ),
    ] {
        for (key, visible) in order {
            register_from(held(key, true, visible), value);
        }
        // The hidden id is the smaller one, so a rule by id alone would pick it.
        assert!(hidden < shown);
        assert_eq!(
            header_of(value),
            entry_marker(SecretKind::VaultValue, &shown)
        );
    }
    assert_eq!(
        numbered_marker(&hidden),
        None,
        "a hidden item has no number"
    );
    assert!(numbered_marker(&shown).is_some());
}

#[test]
fn a_value_only_a_hidden_or_unproven_item_holds_reads_as_the_bare_kind() {
    let key = id(0x0c0c);
    let hidden = "sources only hidden value 0003";
    register_from(held(&key, true, false), hidden);
    assert_eq!(header_of(hidden), "vault");
    // The id has the shape the app makes, and the caller cannot say the app made the item.
    let imported_key = id(0x0d0d);
    let imported = "sources imported value 0004";
    register_from(held(&imported_key, false, true), imported);
    assert_eq!(header_of(imported), "vault");
    assert_eq!(numbered_marker(&imported_key), None);
}

#[test]
fn the_smallest_visible_app_made_id_names_the_value_in_either_order() {
    let (low, high) = (id(0x0e01), id(0x0e02));
    for (value, order) in [
        ("sources two visible, low first 0005", [&low, &high]),
        ("sources two visible, high first 0006", [&high, &low]),
    ] {
        for key in order {
            register_from(held(key, true, true), value);
        }
        assert_eq!(header_of(value), entry_marker(SecretKind::VaultValue, &low));
    }
}

#[test]
fn an_app_id_is_known_only_as_a_whole_and_never_when_it_holds_a_value() {
    let made = "vibe-work-secret-0f0f0f0f0f0f0f0f";
    register_app_id(made);
    assert!(is_app_id(made));
    // Only the whole text: a longer text that holds the id, or a part of it, is not an id.
    assert!(!is_app_id(&format!("copy of {made}")));
    assert!(!is_app_id("vibe-work-secret-0f0f0f0f"));
    // Only an id of the shape the app makes is kept; a name, whatever it holds, is not.
    register_app_id("Stationery deploy token");
    assert!(!is_app_id("Stationery deploy token"));
    // An id that holds a registered value is no id, also when the value arrived after it.
    let leaky = "vibe-work-secret-sources leaky value 0007";
    register_app_id(leaky);
    register_from(held(&id(0x0f01), true, true), "sources leaky value 0007");
    assert!(!is_app_id(leaky));
}

/// An id the app made is public except for its random part. The shape and the stamp are all the app can check, so an
/// imported item can carry both and put a piece of another value in that part: such an id is no app id. The fixed prefix
/// ("vibe-work-secret-") is public text and shelters nothing, so a value that shares it with every id changes nothing.
#[test]
fn an_app_id_whose_random_part_shares_a_run_with_a_value_is_no_app_id() {
    // The value shares "-secret-" with every id, and "-secret-a" with one that begins its random part with a.
    register_from(
        held(&id(0x1100), true, true),
        "my-secret-value for prefix 0008",
    );
    let genuine = "vibe-work-secret-0f1e2d3c4b5a6978";
    let near_prefix = "vibe-work-secret-ab01cd23ef456789";
    register_app_id(genuine);
    register_app_id(near_prefix);
    assert!(is_app_id(genuine), "the shared prefix alone is no overlap");
    // One character of the random part joins the prefix run: below the six of the rule.
    register_from(
        held(&id(0x1101), true, true),
        "other-secret-ab then more 0009",
    );
    assert!(is_app_id(near_prefix));
    // Six characters of the random part are a piece of the value, and so is a longer stretch around them.
    let forged = "vibe-work-secret-4c2e9a0123456789";
    let crossing = "vibe-work-secret-7a7b7c7d7e7f7081";
    register_app_id(forged);
    register_app_id(crossing);
    assert!(is_app_id(forged));
    register_from(
        held(&id(0x1102), true, true),
        "token-4c2e9a-vault value 0010",
    );
    register_from(
        held(&id(0x1103), true, true),
        "pre-secret-7a7b7c7d7e7 value 0011",
    );
    assert!(!is_app_id(forged), "a piece of a value in the random part");
    assert!(
        !is_app_id(crossing),
        "six characters of the random part inside a longer run"
    );
    assert!(is_app_id(genuine));
}
