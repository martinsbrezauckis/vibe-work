//! Focused file tests for startup default access migration and the read-only new-session lookup.

use super::{ACCEPT_EDITS, FULL_ACCESS, configured_default, normalize};

fn home_with(source: Option<&str>) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    if let Some(source) = source {
        std::fs::write(home.path().join("config.toml"), source).unwrap();
    }
    home
}

#[test]
fn retired_and_missing_defaults_are_saved_once() {
    for source in [
        None,
        Some("default_approval_policy = 'ask'\n"),
        Some("default_approval_policy = 'vw-plan'\n"),
        Some("default_approval_policy = 'plan'\n"),
        Some("default_approval_policy = 'smart-approve'\n"),
        Some("default_approval_policy = 'unknown'\n"),
        Some("default_approval_policy = 42\n"),
    ] {
        let home = home_with(source);
        let path = home.path().join("config.toml");
        assert_eq!(configured_default(home.path()), None);
        assert!(normalize(home.path()).unwrap(), "{source:?}");
        assert_eq!(configured_default(home.path()), Some(ACCEPT_EDITS));
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!normalize(home.path()).unwrap(), "{source:?}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), saved);
    }
}

#[test]
fn full_and_accept_edits_defaults_remain_byte_identical() {
    for (policy, expected) in [(FULL_ACCESS, FULL_ACCESS), (ACCEPT_EDITS, ACCEPT_EDITS)] {
        let source = format!(
            "# keep this header\ndefault_approval_policy = '{policy}' # keep this note\nactive_model = 'large-4'\n"
        );
        let home = home_with(Some(&source));
        assert_eq!(configured_default(home.path()), Some(expected));
        assert!(!normalize(home.path()).unwrap());
        assert_eq!(
            std::fs::read_to_string(home.path().join("config.toml")).unwrap(),
            source
        );
    }
}

#[test]
fn normalization_preserves_other_settings_and_default_comments() {
    let source = "# settings\ndefault_approval_policy = 'ask' # person's old choice\nactive_model = 'large-4'\n\n[custom]\nvalue = 17\n";
    let home = home_with(Some(source));
    assert!(normalize(home.path()).unwrap());
    let saved = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    assert!(saved.starts_with("# settings\ndefault_approval_policy = \"accept-edits\" # person's old choice\nactive_model = 'large-4'\n"), "{saved}");
    assert!(saved.ends_with("\n[custom]\nvalue = 17\n"), "{saved}");
}

#[test]
fn invalid_toml_and_non_scalar_default_are_left_alone() {
    for source in ["broken = [\n", "[default_approval_policy]\nchild = 'ask'\n"] {
        let home = home_with(Some(source));
        assert!(normalize(home.path()).is_err());
        assert_eq!(configured_default(home.path()), None);
        assert_eq!(
            std::fs::read_to_string(home.path().join("config.toml")).unwrap(),
            source
        );
    }
}

#[cfg(unix)]
#[test]
fn linked_or_special_config_is_not_read_or_written() {
    use std::os::unix::fs::symlink;

    let outer = tempfile::tempdir().unwrap();
    let target = outer.path().join("target.toml");
    let source = "default_approval_policy = 'ask'\n";
    std::fs::write(&target, source).unwrap();
    let linked = home_with(None);
    let link = linked.path().join("config.toml");
    symlink(&target, &link).unwrap();
    assert!(normalize(linked.path()).is_err());
    assert_eq!(configured_default(linked.path()), None);
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), source);

    let special = home_with(None);
    std::fs::create_dir(special.path().join("config.toml")).unwrap();
    assert!(normalize(special.path()).is_err());
    assert_eq!(configured_default(special.path()), None);
}

#[test]
fn oversized_config_is_left_alone() {
    let source = format!(
        "default_approval_policy = 'ask'\n{}",
        "# padding\n".repeat(110_000)
    );
    let home = home_with(Some(&source));
    assert!(normalize(home.path()).is_err());
    assert_eq!(configured_default(home.path()), None);
    assert_eq!(
        std::fs::read_to_string(home.path().join("config.toml")).unwrap(),
        source
    );
}
