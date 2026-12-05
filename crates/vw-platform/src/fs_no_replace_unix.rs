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

/// Best-effort placement against concurrent changes in the opened directory. If Linux
/// links through the verified handle, source cleanup leaves that link at the destination.
/// Cleanup and the fallback rename resolve the source name at the final
/// call, so a change after the last check can affect a different entry.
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
            Ok(()) => {
                let after = stat_entry(dir, from)
                    .map_err(|e| mismatch_error(&format!("held entry missing after link: {e}")))?;
                if !expected.matches_after_link(after) {
                    return Err(mismatch_error("held entry changed before cleanup"));
                }
                unlinkat(dir, from, AtFlags::empty()).map_err(io::Error::from)?;
                let post = stat_handle(file)?;
                if post.nlink() != expected.nlink() {
                    return Err(mismatch_error("held entry swapped during unlink"));
                }
                return Ok(());
            }
            Err(Errno::EXIST) => return Err(io::Error::from(Errno::EXIST)),
            Err(err) if is_linkat_fallback_errno(err) => {}
            Err(err) => return Err(io::Error::from(err)),
        }
        verify_entry_matches(dir, Some(file), expected, from)?;
    }
    rename(dir, from, to)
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
