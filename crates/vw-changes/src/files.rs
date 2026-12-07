//! Working-tree writes and deletes for Revert, through anchored directory handles.
//!
//! Parents are opened one component at a time without following links. Temporary files are created
//! exclusively next to the target. Name-based placement and cleanup are best effort against concurrent writes.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
#[cfg(unix)]
use cap_std::fs::OpenOptionsExt as _;
use cap_std::fs::{Dir, OpenOptions};

use crate::error::ChangesError;
use crate::paths;

pub(super) static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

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
pub(super) fn parent(
    root: &CheckedRoot,
    rel: &[u8],
    create: bool,
) -> Result<(Dir, OsString), ChangesError> {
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

#[cfg(test)]
thread_local! {
    pub(crate) static NON_UNIQUE_IDENTITIES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The file identity used for conservative alias checks across paths.
pub(crate) fn identity_key(
    root: &CheckedRoot,
    rel: &[u8],
) -> Result<Option<(u64, u64)>, ChangesError> {
    let found = identity(root, rel)?.map(|(id, _)| id.components());
    #[cfg(test)]
    if NON_UNIQUE_IDENTITIES.with(std::cell::Cell::get) {
        return Ok(found.map(|_| (1, 1)));
    }
    Ok(found)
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

#[derive(Clone, Copy)]
enum ContentHash<'a> {
    GitBlob(&'a str),
    WorkingSha256,
}

/// SHA-256 hex digest of an in-memory working-tree byte slice or symlink target.
pub(crate) fn sha256_bytes(bytes: &[u8]) -> String {
    use sha1::Digest as _;
    hex::encode(sha2::Sha256::digest(bytes))
}

/// SHA-256 hex digest of a regular file streamed from one non-following handle.
pub(crate) fn file_sha256(path: &Path) -> std::io::Result<String> {
    let mut file = crate::read_fixed::open_nofollow_regular(path)?;
    stream_sha256(&mut file)
}

/// Verifies that the working-tree content of `file` still matches the digest from the reviewed diff.
pub(crate) fn verify_content(
    root: &CheckedRoot,
    object_format: &str,
    file: &crate::model::FileChange,
) -> Result<(), ChangesError> {
    let limit = match file.content {
        crate::model::ContentKind::Text | crate::model::ContentKind::Binary => {
            crate::MAX_COMPARE_BYTES as u64
        }
        crate::model::ContentKind::TooLarge => u64::MAX,
        crate::model::ContentKind::LargeUntracked => crate::review::MAX_LARGE_REVERT_BYTES,
        crate::model::ContentKind::Submodule => return Ok(()),
    };
    if file.content == crate::model::ContentKind::LargeUntracked && file.content_sha256.is_none() {
        return Err(ChangesError::Stale {
            path: file.path.clone(),
        });
    }
    if let Some(expected_sha256) = &file.content_sha256 {
        return match content_sha256(root, &file.raw_path, limit)? {
            Content::Id(now) if now == *expected_sha256 => Ok(()),
            _ => Err(ChangesError::Stale {
                path: file.path.clone(),
            }),
        };
    }
    let Some(blob) = &file.blob else {
        return Ok(());
    };
    match content_id(root, &file.raw_path, object_format, limit)? {
        Content::Id(now) if now == *blob => Ok(()),
        _ => Err(ChangesError::Stale {
            path: file.path.clone(),
        }),
    }
}

/// The SHA-256 digest of the file or link at `rel` as it is right now, read through the anchored parent;
/// a file longer than `limit` bytes is not read (unless `limit == u64::MAX`, which streams cleanly).
pub(crate) fn content_sha256(
    root: &CheckedRoot,
    rel: &[u8],
    limit: u64,
) -> Result<Content, ChangesError> {
    content_hash(root, rel, ContentHash::WorkingSha256, limit)
}

/// The blob id of the file or link at `rel` as it is right now, read through the anchored parent. `format`
/// is the repository's object format; a file longer than `limit` bytes is not read.
pub(crate) fn content_id(
    root: &CheckedRoot,
    rel: &[u8],
    format: &str,
    limit: u64,
) -> Result<Content, ChangesError> {
    content_hash(root, rel, ContentHash::GitBlob(format), limit)
}

fn content_hash(
    root: &CheckedRoot,
    rel: &[u8],
    kind: ContentHash<'_>,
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
        #[cfg(any(unix, windows))]
        {
            let link = dir
                .read_link_contents(&leaf)
                .map_err(|error| ChangesError::io("read", &full, error))?;
            crate::worktree::link_bytes(&link)
        }
        #[cfg(not(any(unix, windows)))]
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
        match kind {
            ContentHash::WorkingSha256 => {
                return stream_sha256_bounded(&mut file, limit)
                    .map_err(|error| ChangesError::io("read", &full, error));
            }
            ContentHash::GitBlob(format) if limit == u64::MAX => {
                let held_len = file
                    .metadata()
                    .map_err(|error| ChangesError::io("inspect", &full, error))?
                    .len();
                return stream_id(&mut file, held_len, format)
                    .map_err(|error| ChangesError::io("read", &full, error));
            }
            ContentHash::GitBlob(_) => {}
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
    let hashed = match kind {
        ContentHash::GitBlob(format) => crate::objects::blob_id(format, &bytes),
        ContentHash::WorkingSha256 => sha256_bytes(&bytes),
    };
    Ok(Content::Id(hashed))
}

pub(super) fn stream_sha256(file: &mut std::fs::File) -> std::io::Result<String> {
    hash_sha256(file).map(|(_, digest)| digest)
}

pub(super) fn stream_sha256_bounded(
    file: &mut std::fs::File,
    limit: u64,
) -> std::io::Result<Content> {
    use std::io::Read as _;
    let (read, digest) = hash_sha256(file.take(limit.saturating_add(1)))?;
    Ok(if read <= limit {
        Content::Id(digest)
    } else {
        Content::TooLong
    })
}

fn hash_sha256(mut reader: impl std::io::Read) -> std::io::Result<(u64, String)> {
    use sha1::Digest as _;
    let mut digest = sha2::Sha256::new();
    let mut buf = [0_u8; 16384];
    let mut read = 0;
    loop {
        let count = reader.read(&mut buf)?;
        if count == 0 {
            break;
        }
        read += count as u64;
        digest.update(&buf[..count]);
    }
    Ok((read, hex::encode(digest.finalize())))
}

// Hash the anchored file without holding its contents in memory. A size change during the read is stale.
pub(super) fn stream_id(
    file: &mut std::fs::File,
    len: u64,
    format: &str,
) -> std::io::Result<Content> {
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
    #[cfg(test)]
    if format != "sha256"
        && let Some(colliding) =
            crate::objects::TEST_STREAM_COLLISION_ID.with(|slot| slot.borrow().clone())
    {
        return Ok(Content::Id(colliding));
    }
    Ok(Content::Id(hex::encode(digest.finalize())))
}

/// Cached lowercase folder listings so bulk case-twin checks list each parent folder once.
#[derive(Default)]
pub(crate) struct CaseTwinCache {
    folders: std::collections::HashMap<String, std::collections::HashSet<String>>,
    #[cfg(test)]
    pub(crate) dir_reads: usize,
}

impl CaseTwinCache {
    /// Whether the folder of `rel` holds an entry whose name equals the leaf when case is ignored (the
    /// leaf's own spelling included). On a case-insensitive file system writing `rel` would replace such an
    /// entry.
    pub(crate) fn has_case_twin(
        &mut self,
        root: &CheckedRoot,
        rel: &[u8],
    ) -> Result<bool, ChangesError> {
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
        let parent_rel = match rel.iter().rposition(|b| *b == b'/') {
            Some(at) => String::from_utf8_lossy(&rel[..at]).to_lowercase(),
            None => String::new(),
        };
        let entries = match self.folders.entry(parent_rel) {
            std::collections::hash_map::Entry::Occupied(hit) => hit.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => {
                #[cfg(test)]
                {
                    self.dir_reads += 1;
                }
                let mut names = std::collections::HashSet::new();
                for entry in dir
                    .entries()
                    .map_err(|error| ChangesError::io("list", &full, error))?
                {
                    let entry = entry.map_err(|error| ChangesError::io("list", &full, error))?;
                    names.insert(entry.file_name().to_string_lossy().to_lowercase());
                }
                slot.insert(names)
            }
        };
        Ok(entries.contains(&leaf.to_string_lossy().to_lowercase()))
    }
}

/// What an action saw of one path: its file identity, length and modification time.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    pub(super) identity: Option<(u64, u64)>,
    pub(super) len: u64,
    pub(super) modified: Option<std::time::SystemTime>,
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
    } else if meta.file_type().is_symlink() {
        let stat = vw_platform::fs_no_replace::stat_entry(&dir, &leaf)
            .map_err(|error| ChangesError::io("identify", &full, error))?;
        crate::hold_recovery::symlink_identity(stat)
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

/// The paths an action is about to change, as they were when it decided what to do. A change visible
/// at the watch check is `Stale`. On Linux and macOS, final name-based operations are best effort
/// against a writer acting between entry verification and the final call. Windows verified placement
/// and deletion use the checked handle.
pub(crate) struct Watch {
    started: std::time::SystemTime,
    seen: std::collections::HashMap<Vec<u8>, Option<Stamp>>,
}

impl Watch {
    /// `started` is read before the action looked at the working tree.
    pub(crate) fn for_files(
        root: &CheckedRoot,
        started: std::time::SystemTime,
        files: &[&crate::model::FileChange],
    ) -> Result<Self, ChangesError> {
        let mut paths: Vec<&[u8]> = Vec::new();
        for file in files {
            paths.push(&file.raw_path);
            if let Some(old) = &file.raw_old_path {
                paths.push(old);
            }
        }
        Self::new(root, started, &paths)
    }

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

    pub(super) fn started(&self) -> std::time::SystemTime {
        self.started
    }

    pub(super) fn stamp_for(&self, rel: &[u8]) -> Option<&Option<Stamp>> {
        self.seen.get(rel)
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

#[path = "files/link_preflight.rs"]
pub(crate) mod link_preflight;

#[cfg(not(unix))]
pub(crate) use link_preflight::check_links;
#[cfg(all(test, windows))]
pub(crate) use link_preflight::{LINK_CLEANUP_FAIL, LINK_PROBE_DENY};
use link_preflight::{link_create_error, make_symlink};

#[path = "files_mutate.rs"]
mod mutate;

#[cfg(test)]
pub(crate) use mutate::{AFTER_HOLD_CHECK, AFTER_VERIFY_CHECK, FAIL_NEXT_HOLD_UNLINK};
pub(crate) use mutate::{Expected, delete_verified, rename_back_verified, write_verified};

/// Places a baseline file in an unoccupied destination within an opened parent.
/// On Linux and macOS, temporary-file placement and cleanup are best effort against concurrent
/// changes to the name.
pub(crate) fn write_no_replace(
    root: &CheckedRoot,
    rel: &[u8],
    bytes: &[u8],
    mode: &str,
) -> Result<(), ChangesError> {
    write_after_check(root, rel, bytes, mode, true, || {})
}

fn write_after_check(
    root: &CheckedRoot,
    rel: &[u8],
    bytes: &[u8],
    mode: &str,
    no_replace: bool,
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
    #[cfg(test)]
    AFTER_WRITE_CHECK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook(&full);
        }
    });
    after_check();
    for _ in 0..1000 {
        let tmp = format!(
            ".vw-revert-{}-{}.tmp",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        );
        let created = if mode == "120000" {
            make_symlink(&dir, &full, bytes, &tmp)
        } else {
            write_new(&dir, &tmp, bytes, mode == "100755").map(|()| None)
        };
        match created {
            Ok(Some(link)) => {
                return link_preflight::place_created_link(&dir, &link, &tmp, &leaf, &full, rel);
            }
            Ok(None) => {
                // Placement and error cleanup use the temporary name in the opened parent.
                // A concurrent writer can change that name before the final call.
                let placed = if no_replace {
                    vw_platform::fs_no_replace::rename(&dir, std::ffi::OsStr::new(&tmp), &leaf)
                } else {
                    dir.rename(&tmp, &dir, &leaf)
                };
                return placed.map_err(|e| {
                    let _ = dir.remove_file(&tmp);
                    if no_replace && e.kind() == std::io::ErrorKind::AlreadyExists {
                        ChangesError::Stale {
                            path: paths::display(rel),
                        }
                    } else {
                        ChangesError::io("replace", &full, e)
                    }
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(link_create_error(&tmp, &full, error)),
        }
    }
    Err(ChangesError::Refused(format!(
        "{}: could not create a temporary file",
        paths::display(rel)
    )))
}

// Seam for tests: runs after the pre-write checks and before the temporary file is placed.
#[cfg(test)]
pub(super) type WriteCheckHook = std::cell::RefCell<Option<Box<dyn FnOnce(&Path)>>>;
#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_WRITE_CHECK: WriteCheckHook = const { std::cell::RefCell::new(None) };
}

// Seam for tests: makes the step after the exclusive create fail (a full disk, a refused permission change).
#[cfg(test)]
thread_local! {
    pub(crate) static FAIL_FILL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn write_new(
    dir: &Dir,
    name: &str,
    bytes: &[u8],
    executable: bool,
) -> std::io::Result<()> {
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

// Seam for tests: runs after the pre-delete checks and before the leaf is mutated.
#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_DELETE_CHECK: WriteCheckHook = const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, unix))]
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
    #[cfg(test)]
    AFTER_DELETE_CHECK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook(&full);
        }
    });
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

/// Reports a partially applied revert without hiding a hold-recovery notice or retained-file refusal.
pub(crate) fn partial_error(error: ChangesError, changed: bool) -> ChangesError {
    if changed
        && !matches!(
            &error,
            ChangesError::Refused(message)
                if message.starts_with("Revert stopped:")
                    || message.contains("Both were kept; the previous item is at ")
                    || message.contains("The previous item is kept at ")
                    || message.starts_with("Revert could not verify the previous copy of ")
                    || message.starts_with("Revert found a different item at ")
                    || message.starts_with("Revert could not read its recovery information at ")
                    || message.starts_with("Revert could not remove recovery information at ")
        )
    {
        ChangesError::Refused(
            "Revert stopped after changing some files. The other files were not changed. Open Changes again to see what remains."
                .into(),
        )
    } else {
        error
    }
}
