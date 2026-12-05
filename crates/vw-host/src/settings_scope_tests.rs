//! Exercise chat-home selection with disposable current, legacy and empty histories.

use super::HostSettings;

#[test]
fn older_settings_reset_recovers_saved_managed_chats() {
    let root = tempfile::tempdir().unwrap();
    let settings = root.path().join("settings.json");
    let session = root.path().join("vibe-home/logs/session/unified/chat-id");
    std::fs::create_dir_all(&session).unwrap();
    std::fs::write(session.join("meta.json"), b"fixture metadata").unwrap();

    assert!(HostSettings::load(&settings).share_cli_sessions());

    std::fs::write(session.join("CURRENT"), b"saved generation").unwrap();
    assert!(
        !HostSettings::load(&settings).share_cli_sessions(),
        "a saved managed chat should select the managed home after a settings reset"
    );

    std::fs::write(&settings, br#"{"shareCliSessions":true}"#).unwrap();
    assert!(HostSettings::load(&settings).share_cli_sessions());
}

#[test]
fn older_legacy_session_is_found_without_a_settings_file() {
    let root = tempfile::tempdir().unwrap();
    let settings = root.path().join("settings.json");
    let session = root.path().join("vibe-home/logs/session/session_20261203");
    std::fs::create_dir_all(&session).unwrap();
    std::fs::write(session.join("meta.json"), b"fixture metadata").unwrap();
    assert!(HostSettings::load(&settings).share_cli_sessions());

    std::fs::write(session.join("messages.jsonl"), b"fixture message").unwrap();
    assert!(!HostSettings::load(&settings).share_cli_sessions());
}

#[test]
fn explicit_sharing_survives_reset_and_takes_priority_over_saved_managed_chats() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    let settings = data.join("settings.json");
    let session = data.join("vibe-home/logs/session/unified/chat-id");
    std::fs::create_dir_all(&session).unwrap();
    std::fs::write(session.join("CURRENT"), b"saved generation").unwrap();
    std::fs::write(&settings, br#"{"shareCliSessions":false}"#).unwrap();

    super::session_scope::save(data, true).unwrap();
    super::session_scope::retain(data, false).unwrap();
    assert!(HostSettings::load(&settings).share_cli_sessions());

    std::fs::remove_file(&settings).unwrap();
    assert!(HostSettings::load(&settings).share_cli_sessions());

    let mut ordinary = HostSettings::load(&settings);
    ordinary.auto_download = Some(false);
    ordinary.save(&settings).unwrap();
    assert!(
        !std::fs::read_to_string(&settings)
            .unwrap()
            .contains("shareCliSessions")
    );

    super::session_scope::save(data, false).unwrap();
    assert!(!HostSettings::load(&settings).share_cli_sessions());
    assert_eq!(
        std::fs::read(session.join("CURRENT")).unwrap(),
        b"saved generation"
    );
}

#[test]
fn invalid_retained_scope_falls_back_to_the_legacy_choice() {
    let root = tempfile::tempdir().unwrap();
    let settings = root.path().join("settings.json");
    std::fs::create_dir(root.path().join("vibe-home")).unwrap();
    std::fs::write(root.path().join("vibe-home/chat-scope"), "broken").unwrap();
    std::fs::write(&settings, br#"{"shareCliSessions":false}"#).unwrap();
    assert!(!HostSettings::load(&settings).share_cli_sessions());
    super::session_scope::save(root.path(), true).unwrap();
    assert!(HostSettings::load(&settings).share_cli_sessions());
}
