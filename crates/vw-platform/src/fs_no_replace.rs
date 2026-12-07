//! Directory-relative rename and unlink with identity rechecks and no-replace placement.
//!
//! Used by Revert when placing, restoring, or discarding verified entries inside an anchored directory.

use std::ffi::OsStr;
use std::fs::File;
use std::io;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "fs_no_replace_unix.rs"]
mod imp;

#[cfg(windows)]
#[path = "fs_no_replace_win.rs"]
mod imp;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod imp {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct EntryStat;

    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "no-replace primitives unavailable",
        )
    }

    pub(super) fn rename(_dir: &cap_std::fs::Dir, _from: &OsStr, _to: &OsStr) -> io::Result<()> {
        Err(unsupported())
    }

    pub(super) fn stat_handle(_file: &File) -> io::Result<EntryStat> {
        Err(unsupported())
    }

    pub(super) fn stat_entry(_dir: &cap_std::fs::Dir, _name: &OsStr) -> io::Result<EntryStat> {
        Err(unsupported())
    }

    pub(super) fn open_held_file(_dir: &cap_std::fs::Dir, _name: &OsStr) -> io::Result<File> {
        Err(unsupported())
    }

    pub(super) fn verify_entry_matches(
        _dir: &cap_std::fs::Dir,
        _handle: Option<&File>,
        _expected: &EntryStat,
        _name: &OsStr,
    ) -> io::Result<()> {
        Err(unsupported())
    }

    pub(super) fn place_verified(
        _dir: &cap_std::fs::Dir,
        _handle: Option<&File>,
        _expected: &EntryStat,
        _from: &OsStr,
        _to: &OsStr,
    ) -> io::Result<()> {
        Err(unsupported())
    }

    pub(super) fn unlink_verified(
        _dir: &cap_std::fs::Dir,
        _handle: Option<&File>,
        _expected: &EntryStat,
        _name: &OsStr,
    ) -> io::Result<()> {
        Err(unsupported())
    }
}

pub use imp::EntryStat;
#[cfg(windows)]
pub use imp::LinkCleanupFailure;
#[cfg(windows)]
pub(crate) use imp::{NtCreateFile, ObjectAttributes, UnicodeString};

/// Moves an entry within an already opened folder without replacing an existing entry.
///
/// # Errors
/// Returns the operating system error if the move is unsupported or the destination exists.
pub fn rename(dir: &cap_std::fs::Dir, from: &OsStr, to: &OsStr) -> io::Result<()> {
    imp::rename(dir, from, to)
}

/// Captures identity and metadata for an already-opened handle.
///
/// # Errors
/// Returns an I/O error if handle metadata cannot be read.
pub fn stat_handle(file: &File) -> io::Result<EntryStat> {
    imp::stat_handle(file)
}

/// Captures identity and metadata for a directory entry relative to `dir` without following symlinks.
///
/// # Errors
/// Returns an I/O error if the entry is missing or cannot be inspected.
pub fn stat_entry(dir: &cap_std::fs::Dir, name: &OsStr) -> io::Result<EntryStat> {
    imp::stat_entry(dir, name)
}

/// Opens a held regular file without following symlinks and with platform mutation/sharing protections.
///
/// # Errors
/// Returns an I/O error if the entry cannot be opened safely.
pub fn open_held_file(dir: &cap_std::fs::Dir, name: &OsStr) -> io::Result<File> {
    imp::open_held_file(dir, name)
}

/// Re-verifies that `name` relative to `dir` (and `handle`, when open) still matches `expected`.
///
/// # Errors
/// Returns `InvalidData` if identity or metadata changed, or the underlying I/O error.
pub fn verify_entry_matches(
    dir: &cap_std::fs::Dir,
    handle: Option<&File>,
    expected: &EntryStat,
    name: &OsStr,
) -> io::Result<()> {
    imp::verify_entry_matches(dir, handle, expected, name)
}

/// Checks the held entry and places it at an unoccupied destination.
///
/// Placement on Windows uses the verified handle. On Linux and macOS, the final by-name call
/// resolves the name again, so afterwards the moved or removed entry is compared with the checked
/// one by device and inode number; a different entry is put back (no-replace) and the call
/// refuses or leaves it in place. That is an identity check, not a content recheck: an in-place
/// write to the same inode during the call is not detected. A deliberate hostile race between
/// those steps is an accepted limit. On Linux, source cleanup leaves the verified link at `to`
/// after successful handle-based linking.
///
/// # Errors
/// Returns `AlreadyExists` only if `to` exists and nothing was placed. `InvalidData` reports a
/// detected identity or metadata mismatch, otherwise the underlying I/O error is returned. On
/// Linux, an error after the link to `to` was made (the file is already there) is never
/// `AlreadyExists`: callers keep their record of the placement.
pub fn place_verified(
    dir: &cap_std::fs::Dir,
    handle: Option<&File>,
    expected: &EntryStat,
    from: &OsStr,
    to: &OsStr,
) -> io::Result<()> {
    imp::place_verified(dir, handle, expected, from, to)
}

/// Checks the held entry before deletion relative to `dir`.
///
/// Windows deletes through the verified handle. On Linux and macOS, the final unlink
/// resolves the name again. A concurrent change after the last check can cause the
/// unlink to affect a different entry. A subsequent link-count check can detect some
/// changes after the unlink.
///
/// # Errors
/// Returns `InvalidData` on a detected mismatch or the underlying I/O error.
pub fn unlink_verified(
    dir: &cap_std::fs::Dir,
    handle: Option<&File>,
    expected: &EntryStat,
    name: &OsStr,
) -> io::Result<()> {
    imp::unlink_verified(dir, handle, expected, name)
}

/// Creates a symbolic link inside `dir` pointing to `target` and returns the open link entry.
///
/// # Errors
/// Returns an operating system error, or [`LinkCleanupFailure`] if cleanup of the created placeholder failed.
#[cfg(windows)]
pub fn create_link(
    dir: &cap_std::fs::Dir,
    name: &OsStr,
    target: &std::path::Path,
    directory: bool,
) -> io::Result<std::fs::File> {
    imp::create_link(dir, name, target, directory)
}

#[cfg(test)]
mod tests {
    use super::{open_held_file, rename};
    #[cfg(not(windows))]
    use super::{place_verified, stat_handle, unlink_verified};
    use std::ffi::OsStr;

    #[test]
    fn rename_places_absent_target_and_refuses_occupied_target() {
        let Ok(dir_guard) = tempfile::tempdir() else {
            panic!("tempdir failed");
        };
        let Ok(dir) =
            cap_std::fs::Dir::open_ambient_dir(dir_guard.path(), cap_std::ambient_authority())
        else {
            panic!("open_ambient_dir failed");
        };
        assert!(std::fs::write(dir_guard.path().join("tmp1"), b"from1").is_ok());
        assert!(rename(&dir, OsStr::new("tmp1"), OsStr::new("dest")).is_ok());
        assert_eq!(
            std::fs::read(dir_guard.path().join("dest")).ok(),
            Some(b"from1".to_vec())
        );
        assert!(std::fs::write(dir_guard.path().join("tmp2"), b"from2").is_ok());
        let Err(err) = rename(&dir, OsStr::new("tmp2"), OsStr::new("dest")) else {
            panic!("occupied target must be refused");
        };
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "{err:?}");
        assert_eq!(
            std::fs::read(dir_guard.path().join("dest")).ok(),
            Some(b"from1".to_vec())
        );
        assert_eq!(
            std::fs::read(dir_guard.path().join("tmp2")).ok(),
            Some(b"from2".to_vec())
        );
    }

    fn open_test_hold() -> (tempfile::TempDir, cap_std::fs::Dir, std::fs::File) {
        let Ok(dir_guard) = tempfile::tempdir() else {
            panic!("tempdir failed");
        };
        let Ok(dir) =
            cap_std::fs::Dir::open_ambient_dir(dir_guard.path(), cap_std::ambient_authority())
        else {
            panic!("open_ambient_dir failed");
        };
        assert!(std::fs::write(dir_guard.path().join("hold"), b"original").is_ok());
        let Ok(file) = open_held_file(&dir, OsStr::new("hold")) else {
            panic!("open_held_file failed");
        };
        (dir_guard, dir, file)
    }

    #[cfg(windows)]
    #[test]
    fn held_file_cannot_be_renamed_by_name() {
        let (dir_guard, _dir, file) = open_test_hold();
        let hold = dir_guard.path().join("hold");
        let displaced = dir_guard.path().join("displaced");
        let Err(error) = std::fs::rename(&hold, &displaced) else {
            panic!("held entry was displaced by name");
        };
        eprintln!(
            "Held file rename refused: kind={:?}, raw_os_error={:?}",
            error.kind(),
            error.raw_os_error()
        );
        assert!(matches!(error.raw_os_error(), Some(5 | 32)), "{error:?}");
        assert_eq!(std::fs::read(&hold).ok().as_deref(), Some(&b"original"[..]));
        assert!(displaced.try_exists().is_ok_and(|exists| !exists));

        drop(file);
        assert!(std::fs::rename(&hold, &displaced).is_ok());
        assert_eq!(
            std::fs::read(displaced).ok().as_deref(),
            Some(&b"original"[..])
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn place_and_unlink_refuse_an_entry_swapped_before_verification() {
        let (dir_guard, dir, file) = open_test_hold();
        let Ok(stat) = stat_handle(&file) else {
            panic!("stat_handle failed");
        };

        // Swap the hold entry on disk while handle stays open.
        assert!(
            std::fs::rename(
                dir_guard.path().join("hold"),
                dir_guard.path().join("displaced")
            )
            .is_ok()
        );
        assert!(std::fs::write(dir_guard.path().join("hold"), b"replacement").is_ok());

        let Err(place_err) = place_verified(
            &dir,
            Some(&file),
            &stat,
            OsStr::new("hold"),
            OsStr::new("dest"),
        ) else {
            panic!("swapped hold must not be placed");
        };
        assert_eq!(place_err.kind(), std::io::ErrorKind::InvalidData);
        assert!(!dir_guard.path().join("dest").exists());

        let Err(unlink_err) = unlink_verified(&dir, Some(&file), &stat, OsStr::new("hold")) else {
            panic!("swapped hold must not be unlinked");
        };
        assert_eq!(unlink_err.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(
            std::fs::read(dir_guard.path().join("hold")).ok(),
            Some(b"replacement".to_vec())
        );
    }
}
