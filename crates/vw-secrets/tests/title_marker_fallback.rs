//! The title-marker fallback fixture registers the word `connector` as a vault value, which other tests' expected
//! markers contain. Its own test binary, so that value cannot reach the crate's other tests through the
//! process-wide registry.

use vw_secrets::{SecretKind, find, named_marker, register_named};

/// The second re-review's title fixture: every textual fallback collides with a registered value.
#[test]
fn title_marker_fallback_cannot_equal_a_registered_value() {
    let title_value = "synthetic title value with entropy 9Qw7Zx5Pk3";
    register_named(SecretKind::VaultValue, "title source", title_value);
    register_named(
        SecretKind::ConnectorCredential,
        "same credential",
        title_value,
    );
    register_named(SecretKind::VaultValue, "fallback collision", "connector");
    register_named(
        SecretKind::VaultValue,
        "marker collision",
        "[secret withheld: \u{2026}]",
    );
    let marker = named_marker(title_value);
    assert!(
        find(marker.as_bytes()).is_none(),
        "title marker contains a registered value"
    );
}
