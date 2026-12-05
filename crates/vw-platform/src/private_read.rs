//! Bounded regular-file reads below an app-owned directory. Used for settings and Changes snapshots.
//! Holds directory handles while walking the relative path and refuses symbolic links and Windows reparse points.

use std::io::{self, Read};
use std::path::{Component, Path};

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, OpenOptions};

/// Reads at most `limit` bytes from a regular file beneath `root`.
/// Ancestors above the app-owned directory can use platform path aliases.
/// # Errors
/// Returns an error for links, special files, oversized content, or any failed open or read.
pub fn bounded(root: &Path, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut parts = path.components().peekable();
    let mut dir = open_root(root)?;
    while let Some(Component::Normal(name)) = parts.next() {
        if parts.peek().is_none() {
            let mut options = OpenOptions::new();
            options.read(true).follow(FollowSymlinks::No);
            #[cfg(unix)]
            {
                use cap_std::fs::OpenOptionsExt as _;
                options.custom_flags(libc::O_NONBLOCK);
            }
            let file = dir.open_with(name, &options)?.into_std();
            let meta = file.metadata()?;
            check_entry(&meta)?;
            if !meta.is_file() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if meta.len() > limit {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            let mut bytes = Vec::new();
            file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > limit {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            return Ok(bytes);
        }
        dir = dir.open_dir_nofollow(name)?;
        #[cfg(windows)]
        {
            use cap_std::fs::MetadataExt as _;
            use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

            if dir.dir_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
    }
    Err(io::ErrorKind::InvalidInput.into())
}

fn open_root(root: &Path) -> io::Result<Dir> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options.custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0);
    }
    let file = options.open(root.components().collect::<std::path::PathBuf>())?;
    let meta = file.metadata()?;
    check_entry(&meta)?;
    if !meta.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Dir::from_std_file(file))
}

fn check_entry(meta: &std::fs::Metadata) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    if meta.file_type().is_symlink() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}
