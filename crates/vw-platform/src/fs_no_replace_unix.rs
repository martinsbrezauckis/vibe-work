//! Directory-relative no-replace file operations on Linux and macOS.
//!
//! Depends on: `rustix::fs`, `cap_std::fs::Dir`, `cap_fs_ext`. Called by: `fs_no_replace`.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd as _;

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::fs::{Dir, OpenOptions, OpenOptionsExt as _};
use rustix::fs::{
    AtFlags, FileType, RawMode, RenameFlags, Stat, fstat, renameat_with, statat, unlinkat,
};
#[cfg(target_os = "linux")]
use rustix::fs::{CWD, linkat};
#[cfg(target_os = "linux")]
use rustix::io::Errno;

/// Inode and metadata snapshot used to re-verify a directory entry immediately before mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryStat {
    dev: u64,
    ino: u64,
    nlink: u64,
    mode: RawMode,
    size: u64,
    mtime_sec: i64,
    mtime_nsec: i64,
    ctime_sec: i64,
    ctime_nsec: i64,
}

impl EntryStat {
    #[allow(clippy::useless_conversion)]
    fn from_rustix(stat: &Stat) -> Self {
        Self {
            dev: u64::try_from(stat.st_dev).unwrap_or_default(),
            ino: u64::try_from(stat.st_ino).unwrap_or_default(),
            nlink: u64::from(stat.st_nlink),
            mode: stat.st_mode,
            size: u64::try_from(stat.st_size).unwrap_or_default(),
            mtime_sec: i64::from(stat.st_mtime),
            mtime_nsec: i64::try_from(stat.st_mtime_nsec).unwrap_or_default(),
            ctime_sec: i64::from(stat.st_ctime),
            ctime_nsec: i64::try_from(stat.st_ctime_nsec).unwrap_or_default(),
        }
    }

    /// Identifies the symlink itself in this no-follow metadata snapshot.
    #[must_use]
    pub fn symlink_identity(self) -> Option<(u64, u64)> {
        (FileType::from_raw_mode(self.mode) == FileType::Symlink).then_some((self.dev, self.ino))
    }

    #[cfg(target_os = "linux")]
    fn matches_after_link(self, after: Self) -> bool {
        self.dev == after.dev
            && self.ino == after.ino
            && self.mode == after.mode
            && self.size == after.size
            && self.mtime_sec == after.mtime_sec
            && self.mtime_nsec == after.mtime_nsec
            && after.nlink == self.nlink.saturating_add(1)
    }

    pub(super) fn nlink(self) -> u64 {
        self.nlink
    }

    /// True when both snapshots name the same inode on the same device.
    fn same_file(self, other: Self) -> bool {
        self.dev == other.dev && self.ino == other.ino
    }
}

/// Moves the entry the caller checked, then compares the device and inode number of the moved
/// entry with the checked one. That is an identity check only, not a content or metadata
/// recheck: an in-place write to the same inode between the caller's earlier metadata check and
/// this move is not detected here (accepted syscall-race limit, see `place_verified`).
/// The rename resolves `from` at the call, so another program may have put a different file
/// there since the check. Such a file is moved back (no-replace, so nothing is overwritten) and
/// the move is refused. A deliberate hostile race between the identity check and the move back
/// stays an accepted limit.
fn rename_checked(dir: &Dir, from: &OsStr, to: &OsStr, expected: &EntryStat) -> io::Result<()> {
    rename(dir, from, to)?;
    if stat_entry(dir, to).is_ok_and(|moved| moved.same_file(*expected)) {
        return Ok(());
    }
    let _ = rename(dir, to, from);
    Err(mismatch_error("entry changed before placement"))
}

/// How many aside names `move_aside` tries before it gives up.
#[cfg(target_os = "linux")]
const ASIDE_TRIES: u32 = 64;

/// Moves `from` to the first free `.vw-revert-aside-<pid>-<n>` name and returns that name. The
/// rename is no-replace, so a file already at a name (a person's file, or an aside an earlier
/// stopped run left under a reused process id) is never touched; the next name is tried.
#[cfg(target_os = "linux")]
fn move_aside(dir: &Dir, from: &OsStr) -> io::Result<String> {
    for attempt in 0..ASIDE_TRIES {
        let aside = format!(".vw-revert-aside-{}-{attempt}", std::process::id());
        match rename(dir, from, OsStr::new(&aside)) {
            Ok(()) => return Ok(aside),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other(
        "no free aside name to clean up the source",
    ))
}

/// Removes the source name left after a successful link. The name is first moved aside, so only
/// the entry that was checked is removed: the moved entry must have the checked device and inode
/// number (an identity check only, not a content or metadata recheck). A different file found
/// there is put back untouched.
#[cfg(target_os = "linux")]
fn unlink_checked(dir: &Dir, from: &OsStr, expected: &EntryStat) -> io::Result<UnlinkOutcome> {
    let aside = move_aside(dir, from)?;
    let aside = OsStr::new(&aside);
    if stat_entry(dir, aside).is_ok_and(|moved| moved.same_file(*expected)) {
        unlinkat(dir, aside, AtFlags::empty()).map_err(io::Error::from)?;
        return Ok(UnlinkOutcome::Removed);
    }
    let _ = rename(dir, aside, from);
    Ok(UnlinkOutcome::OtherFileKept)
}

/// The steps after a successful `linkat`: the checked file is already at the destination, so a
/// failure here is a partial placement and never "nothing was placed". `AlreadyExists` is the
/// error callers read as "no placement, try another name" (they drop their record and retry), so
/// it is turned into another kind; every other kind is kept as it is.
#[cfg(target_os = "linux")]
fn finish_link_placement(
    dir: &Dir,
    file: &File,
    expected: &EntryStat,
    from: &OsStr,
) -> io::Result<()> {
    clean_source_after_link(dir, file, expected, from).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            io::Error::other(format!(
                "placed, but the source was not cleaned up: {error}"
            ))
        } else {
            error
        }
    })
}

#[cfg(target_os = "linux")]
fn clean_source_after_link(
    dir: &Dir,
    file: &File,
    expected: &EntryStat,
    from: &OsStr,
) -> io::Result<()> {
    let after = stat_entry(dir, from)
        .map_err(|e| mismatch_error(&format!("held entry missing after link: {e}")))?;
    if !expected.matches_after_link(after) {
        return Err(mismatch_error("held entry changed before cleanup"));
    }
    #[cfg(test)]
    BEFORE_FINAL_UNLINK.with(|h| h.borrow_mut().take().map(|f| f()));
    // The checked file is already linked at the destination. If another file now has the source
    // name it is left in place and the placement stands.
    if matches!(
        unlink_checked(dir, from, expected)?,
        UnlinkOutcome::OtherFileKept
    ) {
        return Ok(());
    }
    let post = stat_handle(file)?;
    if post.nlink() != expected.nlink() {
        return Err(mismatch_error("held entry swapped during unlink"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
enum UnlinkOutcome {
    Removed,
    OtherFileKept,
}

// Seams for tests: run right before the final by-name call of `place_verified`.
#[cfg(test)]
pub(super) type FinalHook = std::cell::RefCell<Option<Box<dyn FnOnce()>>>;
#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_FINAL_RENAME: FinalHook = const { std::cell::RefCell::new(None) };
    #[cfg(target_os = "linux")]
    pub(super) static BEFORE_FINAL_UNLINK: FinalHook = const { std::cell::RefCell::new(None) };
}

pub(super) fn rename(dir: &Dir, from: &OsStr, to: &OsStr) -> io::Result<()> {
    renameat_with(dir, from, dir, to, RenameFlags::NOREPLACE).map_err(io::Error::from)
}

pub(super) fn stat_handle(file: &File) -> io::Result<EntryStat> {
    fstat(file)
        .map(|s| EntryStat::from_rustix(&s))
        .map_err(io::Error::from)
}

pub(super) fn stat_entry(dir: &Dir, name: &OsStr) -> io::Result<EntryStat> {
    statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .map(|s| EntryStat::from_rustix(&s))
        .map_err(io::Error::from)
}

pub(super) fn open_held_file(dir: &Dir, name: &OsStr) -> io::Result<File> {
    let mut cap_options = OpenOptions::new();
    cap_options
        .read(true)
        .follow(FollowSymlinks::No)
        .custom_flags(libc::O_NONBLOCK);
    dir.open_with(name, &cap_options)
        .map(cap_std::fs::File::into_std)
}

pub(super) fn verify_entry_matches(
    dir: &Dir,
    handle: Option<&File>,
    expected: &EntryStat,
    name: &OsStr,
) -> io::Result<()> {
    if let Some(file) = handle
        && stat_handle(file)? != *expected
    {
        return Err(mismatch_error("held file handle metadata changed"));
    }
    if stat_entry(dir, name)? != *expected {
        return Err(mismatch_error("held directory entry changed"));
    }
    Ok(())
}

/// Placement against concurrent changes in the opened directory. On Linux the verified handle
/// is linked at the destination, then the source name is moved aside and removed only if the
/// moved entry has the checked device and inode number (another file is put back). Once the link
/// exists, no later failure is reported as `AlreadyExists`, which means "nothing was placed".
/// Without a link route the source is renamed and the moved entry is compared the same way
/// afterwards; another file is moved back and the call fails. These are identity checks, not
/// content rechecks: an in-place write to the same inode during the call is not detected. A
/// deliberate hostile race between these steps is an accepted limit.
pub(super) fn place_verified(
    dir: &Dir,
    handle: Option<&File>,
    expected: &EntryStat,
    from: &OsStr,
    to: &OsStr,
) -> io::Result<()> {
    verify_entry_matches(dir, handle, expected, from)?;
    #[cfg(target_os = "linux")]
    if let Some(file) = handle {
        let fd_path = format!("/proc/self/fd/{}", file.as_raw_fd());
        match linkat(CWD, &fd_path, dir, to, AtFlags::SYMLINK_FOLLOW) {
            Ok(()) => return finish_link_placement(dir, file, expected, from),
            Err(Errno::EXIST) => return Err(io::Error::from(Errno::EXIST)),
            Err(err) if is_linkat_fallback_errno(err) => {}
            Err(err) => return Err(io::Error::from(err)),
        }
        verify_entry_matches(dir, Some(file), expected, from)?;
    }
    #[cfg(test)]
    BEFORE_FINAL_RENAME.with(|h| h.borrow_mut().take().map(|f| f()));
    rename_checked(dir, from, to, expected)
}

/// Best-effort identity checking against a concurrent directory writer. The final unlink
/// resolves the name again, so a change after the last check can affect a different entry.
pub(super) fn unlink_verified(
    dir: &Dir,
    handle: Option<&File>,
    expected: &EntryStat,
    name: &OsStr,
) -> io::Result<()> {
    verify_entry_matches(dir, handle, expected, name)?;
    unlinkat(dir, name, AtFlags::empty()).map_err(io::Error::from)?;
    if let Some(file) = handle {
        let post = stat_handle(file)?;
        if post.nlink() != expected.nlink().saturating_sub(1) {
            return Err(mismatch_error("held entry swapped during unlink"));
        }
    }
    Ok(())
}

fn mismatch_error(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(target_os = "linux")]
fn is_linkat_fallback_errno(err: Errno) -> bool {
    err == Errno::PERM
        || err == Errno::ACCESS
        || err == Errno::XDEV
        || err == Errno::NOTSUP
        || err == Errno::OPNOTSUPP
        || err == Errno::NOENT
}

#[cfg(test)]
#[path = "fs_no_replace_unix_tests.rs"]
mod tests;
