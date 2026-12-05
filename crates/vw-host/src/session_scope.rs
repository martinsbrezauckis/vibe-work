//! Stores the chat-home selection in the managed Vibe home so a settings-only reset can keep it.
//! The launch planner migrates older choices. Profiles without a choice recover a saved managed history.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use vw_platform::atomic_file::{MetadataPolicy, replace_file};
use vw_platform::sync::LockRecover;

static WRITE: Mutex<()> = Mutex::new(());

fn scope_file(data: &Path) -> PathBuf {
    data.join("vibe-home/chat-scope")
}

pub(super) fn retained(data: &Path) -> Option<bool> {
    let path = scope_file(data);
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(10)
        .read_to_end(&mut bytes)
        .ok()?;
    match bytes.as_slice() {
        b"shared\n" => Some(true),
        b"separate\n" => Some(false),
        _ => None,
    }
}

pub(super) fn has_saved_chat(data: &Path) -> bool {
    saved_chats(&data.join("vibe-home/logs/session"))
        .next()
        .is_some()
}

/// Recognizes the same saved-chat markers in either Vibe store without opening them.
pub(crate) fn saved_chats(sessions: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    session_dirs(&sessions.join("unified"))
        .filter(|chat| nonempty_file(&chat.join("CURRENT")))
        .chain(session_dirs(sessions).filter(|chat| {
            chat.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("session_"))
                && nonempty_file(&chat.join("meta.json"))
                && nonempty_file(&chat.join("messages.jsonl"))
        }))
}

fn session_dirs(root: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .metadata()
                .is_ok_and(|metadata| metadata.is_dir() && plain_entry(&metadata))
        })
        .map(|entry| entry.path())
}

fn nonempty_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && plain_entry(&metadata) && metadata.len() > 0)
}

/// Recognizes an ordinary entry without following a link or Windows reparse point.
pub(crate) fn plain_entry(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !metadata.file_type().is_symlink()
}

/// Rules out missing or visibly locked destinations for the atomic sharing preference.
pub(crate) fn switch_available(data: &Path) -> bool {
    let path = scope_file(data);
    let writable =
        |metadata: &fs::Metadata| plain_entry(metadata) && !metadata.permissions().readonly();
    if !path
        .parent()
        .and_then(|home| fs::symlink_metadata(home).ok())
        .is_some_and(|metadata| metadata.is_dir() && writable(&metadata))
    {
        return false;
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => metadata.is_file() && writable(&metadata),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

/// Preserve an older explicit or recovered selection without replacing a newer choice.
pub(crate) fn retain(data: &Path, share: bool) -> io::Result<()> {
    let _write = WRITE.lock_or_recover();
    let path = scope_file(data);
    if path.try_exists()? {
        return Ok(());
    }
    write_scope(&path, share)
}

/// Save the person's choice as one atomic update, independently of ordinary settings.
pub(crate) fn save(data: &Path, share: bool) -> io::Result<()> {
    let _write = WRITE.lock_or_recover();
    write_scope(&scope_file(data), share)
}

fn write_scope(path: &Path, share: bool) -> io::Result<()> {
    let home = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(home)?;
    if !fs::symlink_metadata(home)?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    let contents: &[u8] = if share { b"shared\n" } else { b"separate\n" };
    replace_file(path, contents, MetadataPolicy::PreservePermissions)
}
