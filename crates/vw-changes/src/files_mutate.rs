//! Hold-and-verify working-tree writes, deletes, and case-only renames through anchored directory handles.
//!
//! Moves an existing entry to a unique hold name without replacement and checks its identity and
//! content through the held handle when available. Windows uses the checked handle for the final
//! operation. Unix checks the entry before its final name-based mutation, a best-effort check
//! against changes by another directory writer.
//!
//! Depends on: `files`, `objects`, `paths`, `read_fixed`, `vw_platform::fs_no_replace`. Called by: `review`.

use std::ffi::OsStr;
use std::fs::File;
use std::path::Path;
use std::sync::atomic::Ordering;

use vw_platform::fs_no_replace::{
    EntryStat, open_held_file, place_verified, stat_entry, stat_handle, unlink_verified,
    verify_entry_matches,
};

use crate::error::ChangesError;
#[cfg(test)]
use crate::files::{AFTER_DELETE_CHECK, AFTER_WRITE_CHECK, WriteCheckHook};
use crate::files::{
    CheckedRoot, NEXT_TEMP, Watch, link_create_error, make_symlink, parent, write_new,
};
use crate::hold_recovery::{
    FoundEntry, JournalGuard, hold_rel_display, inspect_recorded_entry, symlink_identity,
    unverified_notice,
};
use crate::model::FileChange;
use crate::paths;
use crate::store::SessionDir;

#[path = "files_verify.rs"]
mod verify;
use verify::verify_held_entry;

/// Expected identity and content of an existing entry being replaced, deleted, or renamed back.
pub(crate) struct Expected<'a> {
    watch: &'a Watch,
    object_format: &'a str,
    file: &'a FileChange,
    journal: Option<(&'a SessionDir, &'a Path, (u64, u64))>,
}

impl<'a> Expected<'a> {
    /// Captures the watched stamp, repository object format, and reviewed file metadata.
    pub(crate) fn new(watch: &'a Watch, object_format: &'a str, file: &'a FileChange) -> Self {
        Self {
            watch,
            object_format,
            file,
            journal: None,
        }
    }

    /// Attaches the session journal so an unexpected stop mid-hold can recover on restart.
    pub(crate) fn for_baseline(
        watch: &'a Watch,
        baseline: &'a crate::baseline::Baseline,
        file: &'a FileChange,
    ) -> Self {
        Self::new(watch, &baseline.repo().object_format, file).with_journal(
            baseline.dir(),
            &baseline.repo().root,
            baseline.root_identity(),
        )
    }

    /// Attaches the session journal so an unexpected stop mid-hold can recover on restart.
    pub(crate) fn with_journal(
        mut self,
        dir: &'a SessionDir,
        repo_root: &'a Path,
        root_identity: (u64, u64),
    ) -> Self {
        self.journal = Some((dir, repo_root, root_identity));
        self
    }
}

// Test seams: `AFTER_HOLD_CHECK` runs after moving the target to hold and before verification;
// `AFTER_VERIFY_CHECK` runs after verification and before the final placement, deletion, or restore.
#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_HOLD_CHECK: WriteCheckHook = const { std::cell::RefCell::new(None) };
    pub(crate) static AFTER_VERIFY_CHECK: WriteCheckHook = const { std::cell::RefCell::new(None) };
    pub(crate) static FAIL_NEXT_HOLD_UNLINK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn run_hook(slot: &'static std::thread::LocalKey<WriteCheckHook>, full: &Path) {
    slot.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook(full);
        }
    });
}

fn hold_name() -> String {
    format!(
        ".vw-revert-hold-{}-{}.tmp",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    )
}

fn temp_name() -> String {
    format!(
        ".vw-revert-{}-{}.tmp",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    )
}

fn conflict_error(rel: &[u8], hold: &str) -> ChangesError {
    ChangesError::Refused(format!(
        "{} changed during Revert and another item appeared at that path. Both were kept; the previous item is at {}.",
        paths::display(rel),
        hold_rel_display(rel, hold)
    ))
}

fn hold_kept_error(rel: &[u8], hold: &str, what: &str) -> ChangesError {
    ChangesError::Refused(format!(
        "{} {what}. The previous item is kept at {}.",
        paths::display(rel),
        hold_rel_display(rel, hold)
    ))
}

fn unverified_hold_error(rel: &[u8], hold: &str) -> ChangesError {
    ChangesError::Refused(unverified_notice(rel, hold))
}

fn finish_journal(journal: Option<JournalGuard>) -> Result<(), ChangesError> {
    journal.map_or(Ok(()), JournalGuard::finish)
}

struct HeldEntry {
    name: String,
    file: Option<File>,
    stat: EntryStat,
    is_symlink: bool,
    meta_len: u64,
    meta_modified: Option<std::time::SystemTime>,
}

struct TempEntry {
    name: String,
    file: Option<File>,
    stat: EntryStat,
    identity: Option<(u64, u64)>,
}

impl TempEntry {
    fn discard(self, dir: &cap_std::fs::Dir) {
        let _ = unlink_verified(dir, self.file.as_ref(), &self.stat, OsStr::new(&self.name));
    }
}

fn create_temp(
    dir: &cap_std::fs::Dir,
    rel: &[u8],
    full: &Path,
    bytes: &[u8],
    mode: &str,
) -> Result<TempEntry, ChangesError> {
    for _ in 0..1000 {
        let tmp = temp_name();
        let created = if mode == "120000" {
            make_symlink(dir, full, bytes, &tmp)
        } else {
            write_new(dir, &tmp, bytes, mode == "100755").map(|()| None)
        };
        match created {
            Ok(link) => {
                if mode == "120000" {
                    let stat = if let Some(handle) = &link {
                        stat_handle(handle)
                    } else {
                        stat_entry(dir, OsStr::new(&tmp))
                    }
                    .map_err(|error| {
                        crate::files::link_preflight::link_write_cleanup(
                            &tmp,
                            full.parent().unwrap_or(full),
                            error,
                        )
                    })?;
                    return Ok(TempEntry {
                        name: tmp,
                        file: link,
                        stat,
                        identity: symlink_identity(stat),
                    });
                }
                let file = open_held_file(dir, OsStr::new(&tmp))
                    .map_err(|e| ChangesError::io("open", full, e))?;
                let stat = stat_handle(&file).map_err(|e| ChangesError::io("inspect", full, e))?;
                let identity = vw_platform::final_path::identity(&file)
                    .ok()
                    .map(|(id, _)| id.components());
                return Ok(TempEntry {
                    name: tmp,
                    file: Some(file),
                    stat,
                    identity,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(link_create_error(&tmp, full, error)),
        }
    }
    Err(ChangesError::Refused(format!(
        "{}: could not create a temporary file",
        paths::display(rel)
    )))
}

fn hold_and_open(
    dir: &cap_std::fs::Dir,
    leaf: &OsStr,
    rel: &[u8],
    full: &Path,
    temp: Option<&TempEntry>,
    expected: &Expected<'_>,
    #[cfg(test)] pre_hold_hook: &'static std::thread::LocalKey<WriteCheckHook>,
) -> Result<Option<(HeldEntry, Option<JournalGuard>)>, ChangesError> {
    #[cfg(test)]
    run_hook(pre_hold_hook, full);
    let stamp = expected.watch.stamp_for(rel).and_then(|s| s.as_ref());
    let expected_identity = stamp.and_then(|s| s.identity);
    let expected_is_symlink = expected.file.mode.as_deref() == Some("120000");
    let expected_len = stamp.map(|s| s.len);
    let temp_info = temp.map(|t| (t.name.as_str(), t.identity));
    for _ in 0..1000 {
        let hold = hold_name();
        let name = OsStr::new(&hold);
        if leaf.eq_ignore_ascii_case(name) {
            continue;
        }
        let journal = if let Some((session_dir, repo_root, root_id)) = expected.journal {
            Some(JournalGuard::begin(
                session_dir,
                repo_root,
                root_id,
                rel,
                &hold,
                temp_info,
                expected_identity,
                expected_is_symlink,
                expected_len,
            )?)
        } else {
            None
        };
        // If a known replacement is already at the source, leave it there.
        // The same identity is required again after moving the name.
        let (source, stat) =
            match inspect_recorded_entry(dir, leaf, expected_identity, Some(expected_is_symlink)) {
                FoundEntry::Matched { file, stat, .. } => (file, stat),
                FoundEntry::Missing => {
                    finish_journal(journal)?;
                    return Ok(None);
                }
                FoundEntry::Mismatch | FoundEntry::Unreadable => {
                    finish_journal(journal)?;
                    return Err(ChangesError::Stale {
                        path: paths::display(rel),
                    });
                }
            };
        let moved = place_verified(dir, source.as_ref(), &stat, leaf, name);
        drop(source);
        match moved {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // `place_verified` reports AlreadyExists only when nothing was placed (on Linux it
                // never does once its link step succeeded). Try another name.
                finish_journal(journal)?;
                continue;
            }
            Err(error)
                if matches!(
                    dir.symlink_metadata(name),
                    Err(ref err) if err.kind() == std::io::ErrorKind::NotFound
                ) && matches!(
                    inspect_recorded_entry(dir, leaf, expected_identity, Some(expected_is_symlink)),
                    FoundEntry::Matched { .. }
                ) =>
            {
                finish_journal(journal)?;
                return Err(ChangesError::io("hold", full, error));
            }
            // An error can follow a partial placement. Leave the record for the next recovery.
            Err(_) => return Err(unverified_hold_error(rel, &hold)),
        }
        #[cfg(test)]
        run_hook(&AFTER_HOLD_CHECK, full);
        let FoundEntry::Matched {
            file,
            stat,
            len,
            modified,
        } = inspect_recorded_entry(dir, name, expected_identity, Some(expected_is_symlink))
        else {
            return Err(unverified_hold_error(rel, &hold));
        };
        return Ok(Some((
            HeldEntry {
                name: hold,
                file,
                stat,
                is_symlink: expected_is_symlink,
                meta_len: len,
                meta_modified: modified,
            },
            journal,
        )));
    }
    Err(ChangesError::Refused(format!(
        "{}: could not create a temporary hold file",
        paths::display(rel)
    )))
}

fn kept_or_unverified(
    dir: &cap_std::fs::Dir,
    held: &HeldEntry,
    rel: &[u8],
    reason: &str,
) -> ChangesError {
    if verify_entry_matches(dir, held.file.as_ref(), &held.stat, OsStr::new(&held.name)).is_ok() {
        hold_kept_error(rel, &held.name, reason)
    } else {
        unverified_hold_error(rel, &held.name)
    }
}

fn restore_held(
    dir: &cap_std::fs::Dir,
    held: &HeldEntry,
    leaf: &OsStr,
    rel: &[u8],
    reason: ChangesError,
    journal: Option<JournalGuard>,
) -> ChangesError {
    match place_verified(
        dir,
        held.file.as_ref(),
        &held.stat,
        OsStr::new(&held.name),
        leaf,
    ) {
        Ok(()) => finish_journal(journal).err().unwrap_or(reason),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            conflict_error(rel, &held.name)
        }
        Err(_) => kept_or_unverified(dir, held, rel, "could not be restored during Revert"),
    }
}

fn finish_unlink(
    dir: &cap_std::fs::Dir,
    held: &HeldEntry,
    rel: &[u8],
    kept_reason: &str,
    journal: Option<JournalGuard>,
) -> Result<(), ChangesError> {
    let unlink = || unlink_verified(dir, held.file.as_ref(), &held.stat, OsStr::new(&held.name));
    #[cfg(test)]
    let unlink = || {
        if FAIL_NEXT_HOLD_UNLINK.replace(false) {
            Err(std::io::Error::other("injected hold cleanup failure"))
        } else {
            unlink()
        }
    };
    match unlink() {
        Ok(()) => finish_journal(journal),
        Err(_) => Err(kept_or_unverified(dir, held, rel, kept_reason)),
    }
}

fn ensure_non_dir_exists(
    dir: &cap_std::fs::Dir,
    name: &OsStr,
    rel: &[u8],
    full: &Path,
    dir_suffix: &str,
) -> Result<(), ChangesError> {
    match dir.symlink_metadata(name) {
        Ok(meta) if meta.is_dir() => Err(ChangesError::Refused(format!(
            "{} {dir_suffix}",
            paths::display(rel)
        ))),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(ChangesError::Stale {
            path: paths::display(rel),
        }),
        Err(error) => Err(ChangesError::io("inspect", full, error)),
    }
}

fn verify_or_restore(
    dir: &cap_std::fs::Dir,
    held: &mut HeldEntry,
    leaf: &OsStr,
    rel: &[u8],
    full: &Path,
    expected: &Expected<'_>,
    journal: Option<JournalGuard>,
) -> Result<Option<JournalGuard>, ChangesError> {
    let verified = verify_held_entry(dir, held, full, rel, expected);
    #[cfg(test)]
    run_hook(&AFTER_VERIFY_CHECK, full);
    match verified {
        Ok(true) => Ok(journal),
        Ok(false) => Err(restore_held(
            dir,
            held,
            leaf,
            rel,
            ChangesError::Stale {
                path: paths::display(rel),
            },
            journal,
        )),
        Err(error) => Err(restore_held(dir, held, leaf, rel, error, journal)),
    }
}

/// Replaces an existing file after holding and verifying its identity and content on the held handle.
pub(crate) fn write_verified(
    root: &CheckedRoot,
    rel: &[u8],
    bytes: &[u8],
    mode: &str,
    expected: &Expected<'_>,
) -> Result<(), ChangesError> {
    let full = paths::inside_bytes(&root.path, rel)?;
    let (dir, leaf) = parent(root, rel, true)?;
    ensure_non_dir_exists(&dir, &leaf, rel, &full, "is a folder now: not replaced")?;
    let tmp = create_temp(&dir, rel, &full, bytes, mode)?;
    let (mut held, journal) = match hold_and_open(
        &dir,
        &leaf,
        rel,
        &full,
        Some(&tmp),
        expected,
        #[cfg(test)]
        &AFTER_WRITE_CHECK,
    ) {
        Ok(Some(held)) => held,
        Ok(None) => {
            tmp.discard(&dir);
            return Err(ChangesError::Stale {
                path: paths::display(rel),
            });
        }
        Err(error) => {
            tmp.discard(&dir);
            return Err(error);
        }
    };
    let journal = match verify_or_restore(&dir, &mut held, &leaf, rel, &full, expected, journal) {
        Ok(journal) => journal,
        Err(error) => {
            tmp.discard(&dir);
            return Err(error);
        }
    };
    if verify_entry_matches(&dir, held.file.as_ref(), &held.stat, OsStr::new(&held.name)).is_err() {
        tmp.discard(&dir);
        return Err(unverified_hold_error(rel, &held.name));
    }
    match place_verified(
        &dir,
        tmp.file.as_ref(),
        &tmp.stat,
        OsStr::new(&tmp.name),
        &leaf,
    ) {
        Ok(()) => finish_unlink(
            &dir,
            &held,
            rel,
            "was reverted, but the previous copy could not be removed",
            journal,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            tmp.discard(&dir);
            Err(conflict_error(rel, &held.name))
        }
        Err(error) => {
            tmp.discard(&dir);
            Err(restore_held(
                &dir,
                &held,
                &leaf,
                rel,
                ChangesError::io("replace", &full, error),
                journal,
            ))
        }
    }
}

/// Deletes an existing file or symlink after holding and verifying its identity and content.
pub(crate) fn delete_verified(
    root: &CheckedRoot,
    rel: &[u8],
    expected: &Expected<'_>,
    recheck: impl FnOnce() -> Result<(), ChangesError>,
) -> Result<(), ChangesError> {
    let full = paths::inside_bytes(&root.path, rel)?;
    let (dir, leaf) = match parent(root, rel, false) {
        Ok(found) => found,
        Err(ChangesError::Io { ref source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    match ensure_non_dir_exists(&dir, &leaf, rel, &full, "is a folder: not deleted") {
        Ok(()) => {}
        Err(ChangesError::Stale { .. }) => return Ok(()),
        Err(error) => return Err(error),
    }
    let Some((mut held, journal)) = hold_and_open(
        &dir,
        &leaf,
        rel,
        &full,
        None,
        expected,
        #[cfg(test)]
        &AFTER_DELETE_CHECK,
    )?
    else {
        return Ok(());
    };
    let journal = verify_or_restore(&dir, &mut held, &leaf, rel, &full, expected, journal)?;
    if let Err(error) = recheck() {
        return Err(restore_held(&dir, &held, &leaf, rel, error, journal));
    }
    finish_unlink(
        &dir,
        &held,
        rel,
        "could not be deleted during Revert",
        journal,
    )
}

/// Renames a case-only file back within its anchored parent after holding and verifying its identity and bytes.
pub(crate) fn rename_back_verified(
    root: &CheckedRoot,
    from: &[u8],
    to: &[u8],
    expected: &Expected<'_>,
) -> Result<(), ChangesError> {
    let source = paths::inside_bytes(&root.path, from)?;
    let target = paths::inside_bytes(&root.path, to)?;
    if source.parent() != target.parent() {
        return Err(ChangesError::Refused(format!(
            "{} and {} are in different folders: not renamed",
            paths::display(from),
            paths::display(to)
        )));
    }
    let (dir, from_name) = parent(root, from, false)?;
    let to_name = target
        .file_name()
        .ok_or_else(|| ChangesError::Refused("path has no file name".into()))?;
    ensure_non_dir_exists(&dir, &from_name, from, &source, "is a folder: not renamed")?;
    let Some((mut held, journal)) = hold_and_open(
        &dir,
        &from_name,
        from,
        &source,
        None,
        expected,
        #[cfg(test)]
        &AFTER_WRITE_CHECK,
    )?
    else {
        return Err(ChangesError::Stale {
            path: paths::display(from),
        });
    };
    let journal = verify_or_restore(
        &dir, &mut held, &from_name, from, &source, expected, journal,
    )?;
    match place_verified(
        &dir,
        held.file.as_ref(),
        &held.stat,
        OsStr::new(&held.name),
        to_name,
    ) {
        Ok(()) => finish_journal(journal),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(conflict_error(to, &held.name))
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::InvalidData | std::io::ErrorKind::NotFound
            ) =>
        {
            Err(unverified_hold_error(from, &held.name))
        }
        Err(error) => Err(restore_held(
            &dir,
            &held,
            &from_name,
            from,
            ChangesError::io("rename", &source, error),
            journal,
        )),
    }
}
