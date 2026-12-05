//! Read Git control files and variable working-tree files without waiting on a replaced FIFO.
//! Called by: baseline identity, plain-folder planning, ignore snapshot intake, EOL checks,
//! ignored-start capture, blob hashing, and anchored review reads.
use std::io;
use std::path::Path;

/// Largest Git control or ignore file loaded into memory by [`regular`].
const MAX_CONTROL_BYTES: u64 = 16 << 20;

fn is_regular_path_type(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        meta.is_file() && (meta.file_attributes() & 0x400 == 0)
    }
    #[cfg(not(windows))]
    {
        !meta.file_type().is_symlink() && meta.is_file()
    }
}

/// A checked regular handle for a working-tree leaf. Callers decide whether a
/// missing or changed file is unavailable, stale, or an error.
pub(crate) fn validate_regular(file: &std::fs::File) -> io::Result<()> {
    validate_regular_metadata(&file.metadata()?)
}

/// Validates the type of an opened file after its metadata has been read.
pub(crate) fn validate_regular_metadata(meta: &std::fs::Metadata) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(io::Error::other("reparse working-tree file opened"));
        }
    }
    if meta.is_file() {
        Ok(())
    } else {
        Err(io::Error::other("special working-tree file opened"))
    }
}

fn read_bounded(
    file: &mut std::fs::File,
    limit: Option<u64>,
    limit_err: &str,
) -> io::Result<Vec<u8>> {
    use std::io::Read as _;

    let mut bytes = Vec::new();
    if let Some(max) = limit {
        (&mut *file)
            .take(max.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max {
            return Err(io::Error::other(limit_err));
        }
    } else {
        file.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

/// Opens a working-tree leaf without following symlinks or reparse points and checks the held handle.
pub(crate) fn open_nofollow_regular(path: &Path) -> io::Result<std::fs::File> {
    let named = std::fs::symlink_metadata(path)?;
    if !is_regular_path_type(&named) {
        return Err(io::Error::other("special working-tree file"));
    }
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt as _;

        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(path)?
    };
    #[cfg(not(unix))]
    let file = {
        use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt as _};

        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let dir = cap_std::fs::Dir::open_ambient_dir(parent, cap_std::ambient_authority())?;
        let mut options = cap_std::fs::OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        dir.open_with(name, &options)?.into_std()
    };
    validate_regular(&file)?;
    Ok(file)
}

/// Reads a variable working-tree leaf from one held handle, up to an existing
/// caller limit when supplied. The leaf itself must never be followed.
pub(crate) fn variable(path: &Path, limit: Option<u64>) -> io::Result<Vec<u8>> {
    let named = std::fs::symlink_metadata(path)?;
    if !is_regular_path_type(&named) {
        return Err(io::Error::other("special working-tree file"));
    }
    if let Some(max) = limit
        && named.len() > max
    {
        return Err(io::Error::other("working-tree file exceeded read limit"));
    }
    #[cfg(test)]
    after_check(path);
    let mut file = open_nofollow_regular(path)?;
    read_bounded(&mut file, limit, "working-tree file exceeded read limit")
}

#[cfg(test)]
type Hook = std::cell::RefCell<Option<Box<dyn Fn(&Path)>>>;
#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_CHECK: Hook = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn after_check(path: &Path) {
    AFTER_CHECK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook(path);
        }
    });
}

/// Reads a Git control or ignore file, allowing a symlinked control file only when
/// its opened target is a regular file within [`MAX_CONTROL_BYTES`].
pub(crate) fn regular(path: &Path) -> io::Result<Vec<u8>> {
    regular_within(path, MAX_CONTROL_BYTES)
}

fn regular_within(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let named = std::fs::symlink_metadata(path)?;
    if !named.is_file() && !named.file_type().is_symlink() {
        return Err(io::Error::other("special control file"));
    }
    let target = std::fs::metadata(path)?;
    if !target.is_file() {
        return Err(io::Error::other("special control file target"));
    }
    if target.len() > limit {
        return Err(io::Error::other("control file exceeded read limit"));
    }
    #[cfg(test)]
    after_check(path);
    // The path can change after the type check. On Unix a FIFO still opens immediately with
    // O_NONBLOCK, then the held handle is checked again before its contents are read.
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = options.open(path)?;
    validate_regular(&file)?;
    read_bounded(&mut file, Some(limit), "control file exceeded read limit")
}
