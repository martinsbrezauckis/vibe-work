//! Another setup's native-host manifest, opened and held while Reconnect judges it and until the registry commit.
//!
//! The file is opened without following links, only after no folder above it is a link or junction. On Windows the
//! handle denies write and delete sharing, so nothing can change or move the file between the check and the
//! commit; elsewhere the same identity and bytes are checked again at [`Held::verify`]. The bytes are read through
//! the handle, and the file's identity (volume and file id) and final path are recorded for that second look.
use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use vw_platform::final_path::{FileIdentity, final_path, identity};

/// Largest manifest file Reconnect will open: a real one is a few hundred bytes.
const MAX_BYTES: u64 = 1024 * 1024;

/// A foreign manifest held open from the check through the registry commit.
pub(crate) struct Held {
    /// The open handle. On Windows it keeps write and delete sharing denied for as long as this value lives.
    file: File,
    path: PathBuf,
    id: FileIdentity,
    resolved: PathBuf,
    /// The bytes the check judged, compared again on second look (the handle denies writes only on Windows).
    bytes: Vec<u8>,
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Held {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.resolved == other.resolved
    }
}
impl Eq for Held {}

/// A Windows junction or other reparse point (or any symlink) is not a plain entry even when it reads like one.
pub(super) fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || meta.file_type().is_symlink()
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Checks every ancestor above `path` on Windows. Refuses any reparse point, symlink, non-directory ancestor,
/// or metadata error other than `NotFound`. Missing intermediate ancestors are skipped so higher ancestors
/// (such as a junction above a missing folder) are still inspected before classifying a path as missing.
pub(super) fn plain_ancestors_allow_missing(path: &Path) -> io::Result<()> {
    if !cfg!(windows) {
        return Ok(());
    }
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "registration path must be absolute",
        ));
    }
    for folder in path.ancestors().skip(1) {
        if folder.as_os_str().is_empty() {
            continue;
        }
        match std::fs::symlink_metadata(folder) {
            Ok(meta) => {
                if is_link(&meta) || !meta.is_dir() {
                    return Err(io::Error::other("a folder above the manifest is a link"));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Refuses when any folder above `path` is a link or junction (the file itself is judged at its open). Windows
/// only: no junctions are allowed there; Unix folders such as macOS `/var` are links by design.
fn plain_ancestors(path: &Path) -> io::Result<()> {
    if !cfg!(windows) {
        return Ok(());
    }
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "registration path must be absolute",
        ));
    }
    for folder in path.ancestors().skip(1) {
        if folder.as_os_str().is_empty() {
            continue;
        }
        let meta = std::fs::symlink_metadata(folder)?;
        if is_link(&meta) || !meta.is_dir() {
            return Err(io::Error::other("a folder above the manifest is a link"));
        }
    }
    Ok(())
}

fn open_held(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 1;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }
    #[cfg(not(windows))]
    {
        File::open(path)
    }
}

impl Held {
    /// Opens and holds the plain manifest at `path`; `Ok(None)` when it does not exist. Refuses a link or junction
    /// at or above the file, a non-file, a file over [`MAX_BYTES`], and a file another program has open for
    /// writing or deleting.
    pub(super) fn open(path: &Path) -> io::Result<Option<(Self, Vec<u8>)>> {
        plain_ancestors_allow_missing(path)?;
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if is_link(&meta) {
                    return Err(io::Error::other("not a plain manifest file"));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
        plain_ancestors(path)?;
        let file = open_held(path)?;
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.len() > MAX_BYTES
            || is_link(&meta)
            || is_link(&std::fs::symlink_metadata(path)?)
        {
            return Err(io::Error::other("not a plain manifest file"));
        }
        let mut bytes = Vec::new();
        (&file).take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if u64::try_from(bytes.len()).map_or(true, |len| len > MAX_BYTES) {
            return Err(io::Error::other("not a plain manifest file"));
        }
        let held = Self {
            id: identity(&file)?.0,
            resolved: final_path(&file)?,
            path: path.to_owned(),
            bytes: bytes.clone(),
            file,
        };
        held.verify()?;
        Ok(Some((held, bytes)))
    }

    /// Whether the path still names the file this value holds, unchanged. Called right before the registry commit.
    pub(super) fn verify(&self) -> io::Result<()> {
        let changed = || io::Error::other("the earlier manifest changed during Reconnect");
        plain_ancestors(&self.path)?;
        let now = open_held_again(&self.path)?;
        if identity(&now)?.0 != self.id || final_path(&now)? != self.resolved {
            return Err(changed());
        }
        if identity(&self.file)?.0 != self.id {
            return Err(changed());
        }
        let mut bytes = Vec::new();
        (&now).take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes != self.bytes {
            return Err(changed());
        }
        Ok(())
    }
}

/// A second open of the same path for the identity look: shares everything, so it works next to the held handle.
fn open_held_again(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_ALL: u32 = 7;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_ALL)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if is_link(&std::fs::symlink_metadata(path)?) {
            return Err(io::Error::other("not a plain manifest file"));
        }
        Ok(file)
    }
    #[cfg(not(windows))]
    {
        File::open(path)
    }
}

/// Whether `named` and `ours` are the same existing file: same volume and file id, and the same final path (so a
/// hard link or a differently spelled path that resolves elsewhere does not pass). 8.3 and `\\?\` spellings of one
/// file are the same file; names that differ only by case in a case-sensitive folder are not.
pub(super) fn same_file(named: &Path, ours: &Path) -> bool {
    let both = || -> io::Result<bool> {
        plain_ancestors(named)?;
        plain_ancestors(ours)?;
        if is_link(&std::fs::symlink_metadata(named)?) || is_link(&std::fs::symlink_metadata(ours)?)
        {
            return Ok(false);
        }
        let a = open_meta(named)?;
        let b = open_meta(ours)?;
        Ok(identity(&a)?.0 == identity(&b)?.0 && final_path(&a)? == final_path(&b)?)
    };
    both().unwrap_or(false)
}

/// Opens for identity queries only; on Windows without read access, so a running or exclusively held helper still opens.
fn open_meta(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        vw_platform::final_path::open_metadata(path)
    }
    #[cfg(not(windows))]
    {
        File::open(path)
    }
}
