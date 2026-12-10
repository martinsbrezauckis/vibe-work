//! What follows a deleted chat's working copy: the leftover-copies count is read again, and the folder that held the
//! copy goes once it is empty.
//!
//! Vibe removes a deleted chat's copy itself (a moment after the delete, or not at all when it keeps the copy), so the
//! core cannot know when the list changes: it announces `WorktreesChanged` at once (the record now marks the copy as
//! a leftover) and again when the copy folder is gone.
//! Depends on: `worktrees_remove::placement` (the folder check), `changes_facts`, `vw_platform::child_folder`.
//! Called by: `worktrees::session_deleted`, `worktrees_remove` (the explicit removal).
//! Invariants:
//! - Only the folder that held the copy is removed, only with `remove_dir` (it never removes anything inside), and only
//!   when every part of its path inside Vibe's worktree folder is proven: the copy sat exactly two folders below the
//!   worktree folder (`<bucket>/<copy>`), the bucket is named as Vibe names the folder of the copy's repository
//!   (`<repository folder name>-<12 hex digits>`, `managed_bucket_name`), and it is a plain folder reached without a
//!   link. A folder that cannot be proven Vibe's (a person's own empty folder) is kept.
//! - The wait for Vibe's removal is bounded and never delays the delete's own answer (it runs in its own task).

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::broadcast;

use crate::changes_facts::facts;
use crate::core::Shared;
use crate::event::CoreEvent;

/// How long the core waits for Vibe to remove a deleted chat's copy folder.
pub(crate) const SETTLE: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(250);

/// A chat's working copy: where it is (canonical, read while it exists, so no link stands in its path) and the folder
/// name of the repository it was made from (from the copy's record).
pub(crate) struct Copy {
    folder: PathBuf,
    repo_name: Option<String>,
}

impl Copy {
    #[cfg(test)]
    pub(crate) fn new(folder: PathBuf, repo_name: Option<String>) -> Self {
        Self { folder, repo_name }
    }

    /// The copy at `folder` (which must exist now) of the repository at `repo_root`.
    pub(crate) fn of(folder: &Path, repo_root: &Path) -> Option<Self> {
        Some(Self {
            folder: folder.canonicalize().ok()?,
            repo_name: repo_root
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned),
        })
    }
}

/// The copy of `session_id` when its folder lies inside Vibe's worktree folder, read before the store forgets the chat.
pub(crate) fn copy_folder(shared: &Shared, session_id: &str) -> Option<Copy> {
    let cwd = facts(&shared.store.view(session_id)?.state).cwd?;
    crate::worktrees_remove::placement(&cwd, shared.worktrees.vibe_root())
        .is_none()
        .then_some(())?;
    let repo_root = shared
        .worktrees
        .records()
        .ok()
        .and_then(|records| records.get(session_id))
        .map(|record| record.repo_root);
    Some(Copy {
        folder: cwd.canonicalize().ok()?,
        repo_name: repo_root
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .map(str::to_owned),
    })
}

/// Whether a Vibe outcome of an explicit removal says Vibe removed the copy (the other outcomes leave a folder that is
/// not ours to tidy: a copy Vibe does not manage, one that vanished some other way, one still in use).
pub(crate) fn container_removal_due(vibe_outcome: &str) -> bool {
    vibe_outcome == "removed"
}

/// After an explicit removal: the folder that held the copy goes too when Vibe removed the copy and the folder is Vibe's
/// own and empty ([`remove_empty_container`]).
pub(crate) fn tidy_after_removal(vibe_root: &Path, vibe_outcome: &str, copy: Option<&Copy>) {
    if container_removal_due(vibe_outcome)
        && let Some(copy) = copy
    {
        remove_empty_container(vibe_root, copy);
    }
}

/// True when `name` is how Vibe names the folder holding the copies of the repository folder `repo_name`:
/// `<repo_name>-<12 lowercase hex digits>`.
fn is_vibe_bucket(name: &str, repo_name: &str) -> bool {
    name.strip_prefix(repo_name)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|hash| {
            hash.len() == 12 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// Removes the folder that held the copy `copy` (now gone) when it is Vibe's own and empty (see the module header).
pub(crate) fn remove_empty_container(vibe_root: &Path, copy: &Copy) {
    let Some(repo_name) = copy.repo_name.as_deref() else {
        return;
    };
    let Ok(root) = vibe_root.canonicalize() else {
        return;
    };
    // `<bucket>/<copy>` below the worktree folder, nothing more and nothing less.
    let Ok(rest) = copy.folder.strip_prefix(&root) else {
        return;
    };
    let mut parts = rest.components();
    let (Some(bucket), Some(_), None) = (parts.next(), parts.next(), parts.next()) else {
        return;
    };
    let Some(bucket) = bucket.as_os_str().to_str() else {
        return;
    };
    if !is_vibe_bucket(bucket, repo_name) || copy.folder.exists() {
        return;
    }
    let container = root.join(bucket);
    let verdict = vw_platform::child_folder::judge(&root, &container, |name| name == bucket);
    if verdict != vw_platform::child_folder::Child::Plain {
        return;
    }
    match std::fs::remove_dir(&container) {
        Ok(()) => {
            tracing::info!(folder = ?container, "worktrees: the empty folder of a removed copy was removed");
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) => {}
        Err(error) => {
            tracing::warn!(folder = ?container, %error, "worktrees: the empty folder of a removed copy was not removed");
        }
    }
}

/// Announces the change, waits (up to `limit`) until Vibe has removed `copy`, removes the folder that held it when it
/// is Vibe's own and empty, and announces again so the count is read once more.
pub(crate) async fn settle_deleted_copy(
    events: broadcast::Sender<CoreEvent>,
    vibe_root: PathBuf,
    copy: Option<Copy>,
    limit: Duration,
) {
    // The record marks the copy as a leftover now: a copy Vibe keeps is listed as one.
    let _ = events.send(CoreEvent::WorktreesChanged {});
    let Some(copy) = copy else {
        return;
    };
    let gone = tokio::time::timeout(limit, async {
        while copy.folder.exists() {
            tokio::time::sleep(POLL).await;
        }
    })
    .await
    .is_ok();
    if !gone {
        return;
    }
    remove_empty_container(&vibe_root, &copy);
    let _ = events.send(CoreEvent::WorktreesChanged {});
}

#[cfg(test)]
#[path = "worktrees_settle_tests.rs"]
mod tests;
