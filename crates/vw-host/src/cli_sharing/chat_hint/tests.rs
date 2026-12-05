//! Disposable chat homes for the metadata-only notice. Marker bytes are deliberately opaque.

use std::fs;

use super::*;

struct Homes {
    root: tempfile::TempDir,
    data: PathBuf,
    cli: PathBuf,
}

impl Homes {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let cli = root.path().join("cli-home");
        fs::create_dir_all(data.join("vibe-home/logs/session")).unwrap();
        fs::create_dir_all(cli.join("logs/session")).unwrap();
        Self { root, data, cli }
    }

    fn unified(home: &Path, id: &str) -> PathBuf {
        let chat = home.join("logs/session/unified").join(id);
        fs::create_dir_all(&chat).unwrap();
        fs::write(chat.join("CURRENT"), b"opaque snapshot marker").unwrap();
        chat
    }

    fn active_shared(&self) -> ActiveChatHome {
        ActiveChatHome::Shared(self.cli.join("logs/session"))
    }

    fn detect(&self, active: &ActiveChatHome, share: bool) -> Option<InactiveChatHint> {
        detect(self.data.as_path(), active, Some(&self.cli), share)
    }
}

#[test]
fn finds_either_inactive_home_without_opening_chats() {
    let homes = Homes::new();
    let managed = Homes::unified(&homes.data.join("vibe-home"), "managed-chat");
    let first = homes.detect(&homes.active_shared(), true).unwrap();
    assert_eq!(first.direction, Direction::Managed);
    assert!(homes.detect(&ActiveChatHome::Separate, false).is_none());

    // Both stores now hold chats. A chat added to the active home does not change A's dismissal key.
    let cli = Homes::unified(&homes.cli, "cli-chat");
    assert_eq!(homes.detect(&homes.active_shared(), true), Some(first));
    assert_eq!(
        homes
            .detect(&ActiveChatHome::Separate, false)
            .unwrap()
            .direction,
        Direction::Shared
    );
    assert_eq!(
        fs::read(managed.join("CURRENT")).unwrap(),
        b"opaque snapshot marker"
    );
    assert_eq!(
        fs::read(cli.join("CURRENT")).unwrap(),
        b"opaque snapshot marker"
    );
}

#[test]
fn neither_home_or_incomplete_legacy_chats_are_quiet() {
    let homes = Homes::new();
    assert!(homes.detect(&homes.active_shared(), true).is_none());
    assert!(homes.detect(&ActiveChatHome::Separate, false).is_none());

    let legacy = homes.cli.join("logs/session/session_old");
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("meta.json"), b"opaque metadata").unwrap();
    assert!(homes.detect(&ActiveChatHome::Separate, false).is_none());
    fs::write(legacy.join("messages.jsonl"), b"opaque chat file").unwrap();
    let hint = homes.detect(&ActiveChatHome::Separate, false).unwrap();
    assert_eq!(hint.direction, Direction::Shared);
    assert!(homes.detect(&homes.active_shared(), true).is_none());
}

#[test]
fn changing_the_inactive_set_changes_the_fingerprint() {
    let homes = Homes::new();
    let managed_home = homes.data.join("vibe-home");
    let first = Homes::unified(&managed_home, "first-chat");
    let before = homes.detect(&homes.active_shared(), true).unwrap();
    Homes::unified(&homes.cli, "cli-chat");
    assert!(homes.detect(&ActiveChatHome::Separate, false).is_some());
    Homes::unified(&managed_home, "second-chat");
    let after = homes.detect(&homes.active_shared(), true).unwrap();
    assert_ne!(before.state, after.state);
    // Replacing a chat changes the state even when the count returns to its former value.
    fs::remove_dir_all(first).unwrap();
    assert_ne!(
        before.state,
        homes.detect(&homes.active_shared(), true).unwrap().state
    );
}

#[test]
fn unavailable_pending_and_aliased_routes_do_not_offer_a_switch() {
    let homes = Homes::new();
    let managed = homes.data.join("vibe-home");
    Homes::unified(&managed, "managed-chat");
    Homes::unified(&homes.cli, "cli-chat");
    assert!(homes.detect(&homes.active_shared(), false).is_none());
    assert!(homes.detect(&ActiveChatHome::Separate, true).is_none());
    assert!(
        detect(
            &homes.data,
            &ActiveChatHome::Separate,
            Some(&managed),
            false
        )
        .is_none()
    );
    assert!(detect(&homes.data, &ActiveChatHome::Separate, None, false).is_none());
    assert!(
        detect(
            &homes.data,
            &ActiveChatHome::Shared(homes.root.path().join("different-sessions")),
            Some(&homes.cli),
            true,
        )
        .is_none()
    );
    fs::create_dir(managed.join("chat-scope")).unwrap();
    assert!(homes.detect(&homes.active_shared(), true).is_none());
}

#[test]
fn a_custom_managed_store_does_not_offer_either_direction() {
    let homes = Homes::new();
    let managed = homes.data.join("vibe-home");
    Homes::unified(&managed, "managed-chat");
    Homes::unified(&homes.cli, "cli-chat");
    fs::write(
        managed.join("config.toml"),
        "[session_logging]\nsave_dir = 'work/a-different-store'\n",
    )
    .unwrap();
    assert!(homes.detect(&homes.active_shared(), true).is_none());
    assert!(homes.detect(&ActiveChatHome::Separate, false).is_none());
}

#[cfg(unix)]
#[test]
fn linked_markers_chat_directories_and_store_aliases_are_quiet() {
    let homes = Homes::new();
    let managed = homes.data.join("vibe-home");
    let chat = Homes::unified(&managed, "managed-chat");
    let unified = homes.cli.join("logs/session/unified");
    fs::create_dir_all(&unified).unwrap();
    std::os::unix::fs::symlink(&chat, unified.join("chat-link")).unwrap();
    fs::create_dir(unified.join("held-chat")).unwrap();
    std::os::unix::fs::symlink(chat.join("CURRENT"), unified.join("held-chat/CURRENT")).unwrap();
    assert!(homes.detect(&ActiveChatHome::Separate, false).is_none());

    let alias = homes.root.path().join("cli-alias");
    std::os::unix::fs::symlink(&managed, &alias).unwrap();
    assert!(detect(&homes.data, &ActiveChatHome::Separate, Some(&alias), false).is_none());
}
