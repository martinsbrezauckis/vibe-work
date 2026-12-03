//! Working-tree writes and deletes for Revert, through anchored directory handles.
//!
//! Parents are opened one component at a time without following links. Temporary files are created
//! exclusively next to the target; an existing name is never removed or reused.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
#[cfg(unix)]
use cap_std::fs::OpenOptionsExt as _;
use cap_std::fs::{Dir, OpenOptions};

use crate::error::ChangesError;
use crate::paths;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// A checkout root opened and identified once for a review action.
pub(crate) struct CheckedRoot {
    path: PathBuf,
    dir: Dir,
}

impl CheckedRoot {
    pub(crate) fn open(path: &Path, expected: (u64, u64)) -> Result<Self, ChangesError> {
        let dir = Dir::open_ambient_dir(path, cap_std::ambient_authority())
            .map_err(|e| ChangesError::io("open", path, e))?;
        let handle = dir
            .try_clone()
            .map_err(|e| ChangesError::io("open", path, e))?
            .into_std_file();
        let (identity, _) = vw_platform::final_path::identity(&handle)
            .map_err(|e| ChangesError::io("identify", path, e))?;
        if identity.components() != expected {
            return Err(ChangesError::Refused(
                "The checkout changed since this review started. This action was not run.".into(),
            ));
        }
        Ok(Self {
            path: path.to_path_buf(),
            dir,
        })
    }
}

impl CheckedRoot {
    /// The checkout is still the one this action opened (the path was not swapped for another folder).
    pub(crate) fn verify(&self, expected: (u64, u64)) -> Result<(), ChangesError> {
        Self::open(&self.path, expected).map(|_| ())
    }
}

/// Opens the already-validated path's parent beneath the repository's open directory handle.
fn parent(root: &CheckedRoot, rel: &[u8], create: bool) -> Result<(Dir, OsString), ChangesError> {
    let full = paths::inside_bytes(&root.path, rel)?;
    let relative = full
        .strip_prefix(&root.path)
        .map_err(|_| ChangesError::Refused("path is outside the repository".into()))?;
    let leaf = relative
        .file_name()
        .ok_or_else(|| ChangesError::Refused("path has no file name".into()))?
        .to_os_string();
    let mut dir = root
        .dir
        .try_clone()
        .map_err(|e| ChangesError::io("open", &root.path, e))?;
    if let Some(parent) = relative.parent() {
        for component in parent.components() {
            let name = component.as_os_str();
            match dir.open_dir_nofollow(name) {
                Ok(next) => dir = next,
                Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => {
                    match dir.create_dir(name) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(ChangesError::io("create", &full, e)),
                    }
                    dir = dir
                        .open_dir_nofollow(name)
                        .map_err(|e| ChangesError::io("open", &full, e))?;
                }
                Err(error) => return Err(ChangesError::io("open", &full, error)),
            }
        }
    }
    Ok((dir, leaf))
}

/// Identifies a regular file without following a substituted parent or leaf.
pub(crate) fn identity(
    root: &CheckedRoot,
    rel: &[u8],
) -> Result<Option<(vw_platform::final_path::FileIdentity, u64)>, ChangesError> {
    let full = paths::inside_bytes(&root.path, rel)?;
    let (dir, leaf) = match parent(root, rel, false) {
        Ok(found) => found,
        Err(ChangesError::Io { ref source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    match dir.symlink_metadata(&leaf) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ChangesError::io("inspect", &full, error)),
    }
    #[cfg(test)]
    crate::read_fixed::after_check(&full);
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let file = dir
        .open_with(&leaf, &options)
        .map_err(|error| ChangesError::io("open", &full, error))?
        .into_std();
    crate::read_fixed::validate_regular(&file)
        .map_err(|error| ChangesError::io("open", &full, error))?;
    vw_platform::final_path::identity(&file)
        .map(Some)
        .map_err(|error| ChangesError::io("identify", &full, error))
}

/// Whether nothing at all answers to the exact name `rel` (a missing parent counts). The file system decides
/// what "the same name" means (case, Unicode form, 8.3 names, a casefold folder), so no listing is needed.
pub(crate) fn leaf_absent(root: &CheckedRoot, rel: &[u8]) -> Result<bool, ChangesError> {
    let full = paths::inside_bytes(&root.path, rel)?;
    let (dir, leaf) = match parent(root, rel, false) {
        Ok(found) => found,
        Err(ChangesError::Io { ref source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            return Ok(true);
        }
        Err(error) => return Err(error),
    };
    match dir.symlink_metadata(&leaf) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(ChangesError::io("inspect", &full, error)),
    }
}

/// What [`content_id`] found.
pub(crate) enum Content {
    /// Nothing is there, or it is a folder or another kind of entry.
    Absent,
    /// A file or link with this blob id.
    Id(String),
    /// A file longer than the limit given: not read.
    TooLong,
}

/// The blob id of the file or link at `rel` as it is right now, read through the anchored parent. `format`
/// is the repository's object format; a file longer than `limit` bytes is not read.
pub(crate) fn content_id(
    root: &CheckedRoot,
    rel: &[u8],
    format: &str,
    limit: u64,
) -> Result<Content, ChangesError> {
    use std::io::Read as _;
    let full = paths::inside_bytes(&root.path, rel)?;
    let (dir, leaf) = match parent(root, rel, false) {
        Ok(found) => found,
        Err(ChangesError::Io { ref source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            return Ok(Content::Absent);
        }
        Err(error) => return Err(error),
    };
    let meta = match dir.symlink_metadata(&leaf) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Content::Absent),
        Err(error) => return Err(ChangesError::io("inspect", &full, error)),
    };
    let bytes = if meta.file_type().is_symlink() {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            dir.read_link_contents(&leaf)
                .map_err(|error| ChangesError::io("read", &full, error))?
                .as_os_str()
                .as_bytes()
                .to_vec()
        }
        #[cfg(not(unix))]
        {
            return Ok(Content::Absent);
        }
    } else if meta.is_file() {
        if meta.len() > limit {
            return Ok(Content::TooLong);
        }
        #[cfg(test)]
        crate::read_fixed::after_check(&full);
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        #[cfg(unix)]
        options.custom_flags(libc::O_NONBLOCK);
        let mut file = dir
            .open_with(&leaf, &options)
            .map_err(|error| ChangesError::io("open", &full, error))?
            .into_std();
        crate::read_fixed::validate_regular(&file)
            .map_err(|error| ChangesError::io("open", &full, error))?;
        if limit == u64::MAX {
            return stream_id(&mut file, meta.len(), format)
                .map_err(|error| ChangesError::io("read", &full, error));
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| ChangesError::io("read", &full, error))?;
        if bytes.len() as u64 > limit {
            return Ok(Content::TooLong);
        }
        bytes
    } else {
        return Ok(Content::Absent);
    };
    Ok(Content::Id(crate::objects::blob_id(format, &bytes)))
}

// Hash the anchored file without holding its contents in memory. A size change during the read is stale.
fn stream_id(file: &mut std::fs::File, len: u64, format: &str) -> std::io::Result<Content> {
    use sha1::Digest as _;
    use std::io::Read as _;
    let mut digest: Box<dyn sha1::digest::DynDigest> = if format == "sha256" {
        Box::new(sha2::Sha256::new())
    } else {
        Box::new(sha1::Sha1::new())
    };
    digest.update(format!("blob {len}\0").as_bytes());
    let mut read = 0_u64;
    let mut buf = [0_u8; 16384];
    loop {
        let count = file.read(&mut buf)?;
        if count == 0 {
            break;
        }
        read = read.saturating_add(count as u64);
        if read > len {
            return Ok(Content::TooLong);
        }
        digest.update(&buf[..count]);
    }
    if read != len {
        return Ok(Content::TooLong);
    }
    Ok(Content::Id(hex::encode(digest.finalize())))
}

/// Whether the folder of `rel` holds an entry whose name equals the leaf when case is ignored (the leaf's
/// own spelling included). On a case-insensitive file system writing `rel` would replace such an entry.
pub(crate) fn has_case_twin(root: &CheckedRoot, rel: &[u8]) -> Result<bool, ChangesError> {
    let full = paths::inside_bytes(&root.path, rel)?;
    let (dir, leaf) = match parent(root, rel, false) {
        Ok(found) => found,
        Err(ChangesError::Io { ref source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    let want = leaf.to_string_lossy().to_lowercase();
    for entry in dir
        .entries()
        .map_err(|error| ChangesError::io("list", &full, error))?
    {
        let entry = entry.map_err(|error| ChangesError::io("list", &full, error))?;
        if entry.file_name().to_string_lossy().to_lowercase() == want {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What an action saw of one path: its file identity, length and modification time.
#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    identity: Option<(u64, u64)>,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

fn stamp(root: &CheckedRoot, rel: &[u8]) -> Result<Option<Stamp>, ChangesError> {
    let full = paths::inside_bytes(&root.path, rel)?;
    let (dir, leaf) = match parent(root, rel, false) {
        Ok(found) => found,
        Err(ChangesError::Io { ref source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let meta = match dir.symlink_metadata(&leaf) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ChangesError::io("inspect", &full, error)),
    };
    let identity = if meta.is_file() {
        identity(root, rel)?.map(|(id, _)| id.components())
    } else {
        None
    };
    Ok(Some(Stamp {
        identity,
        len: meta.len(),
        modified: meta
            .modified()
            .ok()
            .map(cap_std::time::SystemTime::into_std),
    }))
}

/// The paths an action is about to change, as they were when it had decided what to do. A path that is
/// different by the time of the write or delete, or that was modified since the action began, is `Stale`:
/// the person's newer edit is never written over or deleted.
pub(crate) struct Watch {
    started: std::time::SystemTime,
    seen: std::collections::HashMap<Vec<u8>, Option<Stamp>>,
}

impl Watch {
    /// `started` is read before the action looked at the working tree.
    pub(crate) fn new(
        root: &CheckedRoot,
        started: std::time::SystemTime,
        paths: &[&[u8]],
    ) -> Result<Self, ChangesError> {
        let mut seen = std::collections::HashMap::new();
        for path in paths {
            seen.insert((*path).to_vec(), stamp(root, path)?);
        }
        Ok(Self { started, seen })
    }

    /// Nothing answered to `rel` when the snapshot was taken.
    pub(crate) fn absent_at_start(&self, rel: &[u8]) -> bool {
        matches!(self.seen.get(rel), Some(None))
    }

    pub(crate) fn check(&self, root: &CheckedRoot, rel: &[u8]) -> Result<(), ChangesError> {
        let Some(before) = self.seen.get(rel) else {
            return Ok(());
        };
        let now = stamp(root, rel)?;
        let modified_since = now
            .as_ref()
            .and_then(|stamp| stamp.modified)
            .is_some_and(|at| at >= self.started && at <= std::time::SystemTime::now());
        if now == *before && !modified_since {
            Ok(())
        } else {
            Err(ChangesError::Stale {
                path: paths::display(rel),
            })
        }
    }
}

/// Writes a baseline file through a directory handle, atomically replacing its leaf.
pub(crate) fn write(
    root: &CheckedRoot,
    rel: &[u8],
    bytes: &[u8],
    mode: &str,
) -> Result<(), ChangesError> {
    write_after_check(root, rel, bytes, mode, || {})
}

fn write_after_check(
    root: &CheckedRoot,
    rel: &[u8],
    bytes: &[u8],
    mode: &str,
    after_check: impl FnOnce(),
) -> Result<(), ChangesError> {
    let full = paths::inside_bytes(&root.path, rel)?;
    let (dir, leaf) = parent(root, rel, true)?;
    if dir.symlink_metadata(&leaf).is_ok_and(|meta| meta.is_dir()) {
        return Err(ChangesError::Refused(format!(
            "{} is a folder now: not replaced",
            paths::display(rel)
        )));
    }
    after_check();
    for _ in 0..1000 {
        let tmp = format!(
            ".vw-revert-{}-{}.tmp",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        );
        let created = if mode == "120000" {
            make_symlink(&dir, bytes, &tmp)
        } else {
            write_new(&dir, &tmp, bytes, mode == "100755")
        };
        match created {
            Ok(()) => {
                // The name was created here, exclusively, a moment ago: on failure remove exactly that entry
                // through the same folder handle, never by guessing at a path.
                return dir.rename(&tmp, &dir, &leaf).map_err(|e| {
                    let _ = dir.remove_file(&tmp);
                    ChangesError::io("replace", &full, e)
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(ChangesError::io("create", &full, error)),
        }
    }
    Err(ChangesError::Refused(format!(
        "{}: could not create a temporary file",
        paths::display(rel)
    )))
}

// Seam for tests: makes the step after the exclusive create fail (a full disk, a refused permission change).
#[cfg(test)]
thread_local! {
    pub(crate) static FAIL_FILL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn write_new(dir: &Dir, name: &str, bytes: &[u8], executable: bool) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let file = dir.open_with(name, &options)?;
    // The name exists now and is ours: any failure below removes exactly this entry through the same
    // folder handle (the file is closed first; an open file cannot be removed on Windows).
    let filled = fill_new(file, bytes, executable);
    if filled.is_err() {
        let _ = dir.remove_file(name);
    }
    filled
}

fn fill_new(mut file: cap_std::fs::File, bytes: &[u8], executable: bool) -> std::io::Result<()> {
    use std::io::Write as _;
    #[cfg(test)]
    if FAIL_FILL.with(std::cell::Cell::get) {
        return Err(std::io::Error::other("injected failure after create"));
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    #[cfg(unix)]
    {
        use cap_std::fs::PermissionsExt as _;
        file.set_permissions(cap_std::fs::Permissions::from_mode(if executable {
            0o755
        } else {
            0o644
        }))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    Ok(())
}

#[cfg(unix)]
fn make_symlink(dir: &Dir, target: &[u8], name: &str) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    dir.symlink_contents(std::ffi::OsStr::from_bytes(target), name)
}

#[cfg(not(unix))]
fn make_symlink(dir: &Dir, target: &[u8], name: &str) -> std::io::Result<()> {
    write_new(dir, name, target, false)
}

/// Deletes the named file or link, never a directory.
pub(crate) fn delete(root: &CheckedRoot, rel: &[u8]) -> Result<(), ChangesError> {
    delete_after_check(root, rel, || {})
}

fn delete_after_check(
    root: &CheckedRoot,
    rel: &[u8],
    after_check: impl FnOnce(),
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
    after_check();
    match dir.symlink_metadata(&leaf) {
        Ok(meta) if meta.is_dir() => Err(ChangesError::Refused(format!(
            "{} is a folder: not deleted",
            paths::display(rel)
        ))),
        Ok(_) => dir
            .remove_file(&leaf)
            .map_err(|e| ChangesError::io("delete", &full, e)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ChangesError::io("inspect", &full, error)),
    }
}

#[cfg(test)]
#[path = "files_race_tests.rs"]
mod race_tests;

/// Renames a case-only file back within its anchored parent.
pub(crate) fn rename_back(root: &CheckedRoot, from: &[u8], to: &[u8]) -> Result<(), ChangesError> {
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
    dir.rename(&from_name, &dir, to_name)
        .map_err(|e| ChangesError::io("rename", &source, e))
}
