//! A durable transaction marker for a review whose starting point is not yet trusted.
//!
//! The marker is written before rediscovery can replace an old baseline. Its presence wins over state.json,
//! including after restart or a hand-off. Only a verified new baseline or an explicit restart clears it.

use std::io;
use std::path::Path;
use vw_changes::SessionDir;
use vw_platform::atomic_file::{MetadataPolicy, replace_file};

const NAME: &str = "starting-point-unknown";

/// Treat even an unreadable marker as present: failure to inspect it is not proof of a safe baseline.
pub(super) fn pending(dir: &SessionDir) -> io::Result<bool> {
    match std::fs::symlink_metadata(dir.path().join(NAME)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Returns whether an earlier unknown state already existed. On a write failure, invalidate the old state
/// as a second line of defense. If all storage operations fail, recovery cannot be guaranteed.
pub(crate) fn mark(dir: &SessionDir) -> io::Result<bool> {
    if pending(dir)? {
        return Ok(true);
    }
    if let Err(error) = replace_file(
        &dir.path().join(NAME),
        b"unknown\n",
        MetadataPolicy::NewFile,
    ) {
        let state = dir.path().join("state.json");
        if replace_file(&state, b"unknown\n", MetadataPolicy::NewFile).is_err() {
            // A directory at this name is also an unreadable state to Baseline::open.
            let _ = std::fs::remove_file(&state);
            let _ = std::fs::create_dir(&state);
        }
        return Err(error);
    }
    Ok(false)
}

pub(super) fn clear(dir: &SessionDir) -> io::Result<()> {
    std::fs::remove_file(dir.path().join(NAME))
}

/// Do not let deadline cleanup delete a pending marker (even when inspecting it fails).
pub(crate) fn remove_if_safe(root: &Path, session_id: &str) {
    if let Ok(dir) = SessionDir::open(root, session_id)
        && matches!(pending(&dir), Ok(false))
    {
        let _ = SessionDir::remove_existing(root, session_id);
    }
}
