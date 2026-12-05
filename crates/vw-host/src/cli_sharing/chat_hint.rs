//! The native chat-list hint. Inspects only entry names and file metadata inside the two Vibe session stores.
//! Called by the host through the Settings command's read-only hint mode.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::settings::session_scope;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Direction {
    Managed,
    Shared,
}

/// Which inactive home has saved chats, and an opaque key for dismissing this set of chats.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct InactiveChatHint {
    direction: Direction,
    state: String,
}

/// The session directory selected for this run, before the next-start preference can change.
#[derive(Clone)]
pub(crate) enum ActiveChatHome {
    Shared(PathBuf),
    Separate,
}

pub(crate) fn detect(
    data: &Path,
    active: &ActiveChatHome,
    cli_home: Option<&Path>,
    share: bool,
) -> Option<InactiveChatHint> {
    let cli_home = cli_home.filter(|path| path.is_absolute())?;
    let managed_home = data.join("vibe-home");
    let managed = managed_home.join("logs/session");
    let cli = cli_home.join("logs/session");
    let (direction, home, sessions) = match active {
        ActiveChatHome::Shared(path) if share && *path == cli => {
            (Direction::Managed, managed_home.as_path(), &managed)
        }
        ActiveChatHome::Separate if !share => (Direction::Shared, cli_home, &cli),
        _ => return None, // A switch is already pending, or the running path is unknown.
    };
    if !session_scope::switch_available(data)
        || !crate::startup_config::uses_default_chat_store(&managed_home)
        || !different_stores(&managed, &cli)
        || ![
            home.join("logs"),
            sessions.clone(),
            sessions.join("unified"),
        ]
        .iter()
        .all(|path| directory_or_missing(path))
    {
        return None;
    }
    let mut chats: Vec<_> = session_scope::saved_chats(sessions).collect();
    if chats.is_empty() {
        return None;
    }
    // The fingerprint is independent of enumeration order and does not change when an existing chat gets a new message.
    chats.sort_unstable();
    let mut digest = Sha256::new();
    for chat in chats {
        digest.update(chat.as_os_str().as_encoded_bytes());
        digest.update([0]);
    }
    Some(InactiveChatHint {
        direction,
        state: hex::encode(digest.finalize()),
    })
}

fn different_stores(managed: &Path, cli: &Path) -> bool {
    match (managed.canonicalize(), cli.canonicalize()) {
        (Ok(a), Ok(b)) => a != b,
        (Ok(_), Err(error)) | (Err(error), Ok(_)) => error.kind() == ErrorKind::NotFound,
        (Err(_), Err(_)) => false,
    }
}

fn directory_or_missing(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(metadata) => metadata.is_dir() && session_scope::plain_entry(&metadata),
        Err(error) => error.kind() == ErrorKind::NotFound,
    }
}

#[cfg(test)]
mod tests;
