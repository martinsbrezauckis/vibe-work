//! Read Git control files and variable working-tree files without waiting on a replaced FIFO.
//! Called by: baseline identity, plain-folder planning, ignore snapshot intake, EOL checks,
//! ignored-start capture, blob hashing, and anchored review reads.
use std::io;
use std::path::Path;

/// A checked regular handle for a working-tree leaf. Callers decide whether a
/// missing or changed file is unavailable, stale, or an error.
pub(crate) fn validate_regular(file: &std::fs::File) -> io::Result<()> {
    if file.metadata()?.is_file() {
        Ok(())
    } else {
        Err(io::Error::other("special working-tree file opened"))
    }
}

/// Reads a variable working-tree leaf from one held handle, up to an existing
/// caller limit when supplied. The leaf itself must never be followed.
pub(crate) fn variable(path: &Path, limit: Option<u64>) -> io::Result<Vec<u8>> {
    use std::io::Read as _;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt as _;

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    let mut file = options.open(path)?;
    validate_regular(&file)?;
    let mut bytes = Vec::new();
    if let Some(max) = limit {
        (&mut file)
            .take(max.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max {
            return Err(io::Error::other("working-tree file exceeded read limit"));
        }
    } else {
        file.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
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

#[cfg(unix)]
pub(crate) fn regular(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let named = std::fs::symlink_metadata(path)?;
    if !named.is_file() && !named.file_type().is_symlink() {
        return Err(io::Error::other("special control file"));
    }
    if !std::fs::metadata(path)?.is_file() {
        return Err(io::Error::other("special control file target"));
    }
    // The path can change after the type check. A FIFO still opens immediately, then
    // the held handle is checked again before its contents are read.
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("special control file opened"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(not(unix))]
pub(crate) fn regular(path: &Path) -> io::Result<Vec<u8>> {
    std::fs::read(path)
}
