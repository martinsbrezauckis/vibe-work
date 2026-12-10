//! Working-tree writes and deletes for Revert, through anchored directory handles.
//!
//! Parents are opened one component at a time without following links. Temporary files are created
//! exclusively next to the target. Revert places a temporary entry only after proving it is still the entry it
//! created with the bytes it wrote (the identity read from the creating handle and a digest of those bytes),
//! and it never removes a temporary entry on a failure path: it keeps the entry and logs it. Name-based
//! placement is best effort against concurrent writes.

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

#[path = "files_content.rs"]
mod content;
#[cfg(all(test, unix))]
pub(crate) use content::content_id;
pub(crate) use content::{
    Content, content_sha256, sha256_bytes, stream_id, stream_sha256, stream_sha256_bounded,
    verify_content,
};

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
pub(crate) use mutate::{
    AFTER_HOLD_CHECK, AFTER_TEMP_WRITTEN, AFTER_VERIFY_CHECK, FAIL_NEXT_HOLD_UNLINK,
};
pub(crate) use mutate::{Expected, delete_verified, rename_back_verified, write_verified};

/// Places a baseline file in an unoccupied destination within an opened parent.
/// The temporary entry is placed only while it still is the entry created here with the bytes written;
/// a failed or refused placement keeps it. On Linux and macOS, placement is best effort against
/// concurrent changes to the name.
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
            make_symlink(&dir, &full, bytes, &tmp).map(|link| (link, None))
        } else {
            write_new(&dir, &tmp, bytes, mode == "100755").map(|written| (None, Some(written)))
        };
        match created {
            Ok((Some(link), _)) => {
                return link_preflight::place_created_link(&dir, &link, &tmp, &leaf, &full, rel);
            }
            Ok((None, written)) => {
                #[cfg(test)]
                run_temp_hook(&BEFORE_TEMP_PLACED, &tmp);
                let name = std::ffi::OsStr::new(&tmp);
                let kept = |reason: &str| {
                    tracing::warn!(
                        temp = %tmp,
                        path = %paths::display(rel),
                        reason,
                        "changes: Revert left the entry at its temporary name as it is"
                    );
                };
                let stale = || ChangesError::Stale {
                    path: paths::display(rel),
                };
                // A person or an agent can give the temporary name to another file, edit the file or link to
                // it before the placement. Only Revert's own entry is placed: it must still be the entry
                // created here, holding the bytes written. Otherwise Revert stops and leaves it alone.
                let Some((held, stat)) = check_created(&dir, name, written, bytes) else {
                    kept("it is not the entry Revert created with the bytes it wrote");
                    return Err(stale());
                };
                let placed = if no_replace {
                    vw_platform::fs_no_replace::place_verified(
                        &dir,
                        held.as_ref(),
                        &stat,
                        name,
                        &leaf,
                    )
                } else {
                    drop(held);
                    dir.rename(&tmp, &dir, &leaf)
                };
                return placed.map_err(|e| {
                    kept("the placement failed");
                    if no_replace
                        && matches!(
                            e.kind(),
                            std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::InvalidData
                        )
                    {
                        stale()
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

// Seams for tests: run on the name of Revert's temporary file after its creating handle is closed, so a test can put
// another file at that name the way a person or an agent could during a long write. `AFTER_FILL_FAILED` runs before
// the cleanup of a failed fill, `BEFORE_TEMP_PLACED` before the finished file is placed at its target.
#[cfg(test)]
pub(super) type TempNameHook = std::cell::RefCell<Option<Box<dyn FnOnce(&str)>>>;
#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_FILL_FAILED: TempNameHook = const { std::cell::RefCell::new(None) };
    pub(crate) static BEFORE_TEMP_PLACED: TempNameHook = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_temp_hook(slot: &'static std::thread::LocalKey<TempNameHook>, name: &str) {
    slot.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook(name);
        }
    });
}

/// What Revert wrote into a temporary entry it created, kept to check the entry again before it is placed.
///
/// `identity` is read from the creating handle (volume and file number), before anything else can touch the
/// name; a link has no creating handle on Unix, so its identity is read by name right after the creation (the
/// same-folder race `fs_no_replace` documents). `sha256` and `len` describe the bytes written (for a link, the
/// link text). A reopened entry is Revert's only while all of it matches.
#[derive(Clone, Copy, Debug)]
pub(super) struct Created {
    pub(super) identity: Option<(u64, u64)>,
    len: u64,
    sha256: [u8; 32],
}

impl Created {
    fn digest(bytes: &[u8]) -> [u8; 32] {
        use sha2::{Digest as _, Sha256};
        Sha256::digest(bytes).into()
    }

    /// The proof for a link entry whose text is `target`.
    pub(super) fn of_link(identity: Option<(u64, u64)>, target: &[u8]) -> Self {
        Self {
            identity,
            len: target.len() as u64,
            sha256: Self::digest(target),
        }
    }

    /// True when `target` is exactly the link text Revert wrote.
    pub(super) fn link_text_matches(&self, target: &[u8]) -> bool {
        target.len() as u64 == self.len && Self::digest(target) == self.sha256
    }

    /// Checks that `held`, opened by name after the creation, is the entry Revert created and still holds
    /// exactly the bytes it wrote: a regular file with the created identity and no other name (a new hard link
    /// is not Revert's), the written length and SHA-256 of its whole content, and metadata unchanged around
    /// the read. Returns the entry's metadata as it was verified.
    ///
    /// # Errors
    /// `InvalidData` when anything differs, otherwise the I/O error.
    pub(super) fn verify_file(
        &self,
        held: &std::fs::File,
    ) -> std::io::Result<vw_platform::fs_no_replace::EntryStat> {
        use sha2::{Digest as _, Sha256};
        use std::io::{Read as _, Seek as _, SeekFrom};
        use vw_platform::fs_no_replace::stat_handle;

        let changed = || {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the temporary file is not the entry Revert wrote",
            )
        };
        let created = self.identity.ok_or_else(changed)?;
        let meta = held.metadata()?;
        crate::read_fixed::validate_regular_metadata(&meta)?;
        let (identity, links) = vw_platform::final_path::identity(held)?;
        if identity.components() != created || links != 1 || meta.len() != self.len {
            return Err(changed());
        }
        let before = stat_handle(held)?;
        let mut reader = held;
        reader.seek(SeekFrom::Start(0))?;
        let (mut hasher, mut buffer, mut total) = (Sha256::new(), [0_u8; 8 * 1024], 0_u64);
        loop {
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            total += read as u64;
            if total > self.len {
                return Err(changed());
            }
            hasher.update(&buffer[..read]);
        }
        if total != self.len || <[u8; 32]>::from(hasher.finalize()) != self.sha256 {
            return Err(changed());
        }
        if stat_handle(held)? != before {
            return Err(changed());
        }
        Ok(before)
    }
}

/// The text of a link target, as written into a temporary link.
#[cfg(unix)]
pub(super) fn link_text(target: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    target.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
pub(super) fn link_text(target: &Path) -> Vec<u8> {
    target.to_string_lossy().into_owned().into_bytes()
}

/// Opens the temporary entry `name` again and proves it is the one Revert created here and still holds the
/// bytes it wrote (see [`Created`]). `written` is the proof `write_new` returned; a link made by name on Unix
/// has none, so its identity is read now and its link text must equal `bytes`. Returns the held handle (files)
/// and the verified metadata, or `None` when the entry cannot be proved Revert's.
fn check_created(
    dir: &Dir,
    name: &std::ffi::OsStr,
    written: Option<Created>,
    bytes: &[u8],
) -> Option<(Option<std::fs::File>, vw_platform::fs_no_replace::EntryStat)> {
    use vw_platform::fs_no_replace::{open_held_file, stat_entry};

    if let Some(written) = written {
        let file = open_held_file(dir, name).ok()?;
        let stat = written.verify_file(&file).ok()?;
        return Some((Some(file), stat));
    }
    let stat = stat_entry(dir, name).ok()?;
    let proof = Created::of_link(stat.symlink_identity(), bytes);
    let target = dir.read_link(name).ok()?;
    let again = stat_entry(dir, name).ok()?;
    (proof.identity.is_some() && again == stat && proof.link_text_matches(&link_text(&target)))
        .then_some((None, stat))
}

/// Creates `name` exclusively and fills it. If the fill fails the entry stays where it is: Revert never removes a
/// temporary entry on a failure path, because after the creating handle is closed the name can lead to another
/// file, an edited file or a new hard link, and no check can bind a later removal to what Revert created. The
/// kept entry is logged. On success it returns the proof of what was created (see [`Created`]).
pub(super) fn write_new(
    dir: &Dir,
    name: &str,
    bytes: &[u8],
    executable: bool,
) -> std::io::Result<Created> {
    let mut options = OpenOptions::new();
    // Read access too: asking a Windows handle for its file identity needs more than write access.
    options.read(true).write(true).create_new(true);
    let file = dir.open_with(name, &options)?.into_std();
    // Read from the creating handle before anything else can touch the name.
    let identity = vw_platform::final_path::identity(&file)
        .ok()
        .map(|(identity, _)| identity.components());
    // `fill_new` owns the handle and closes it on return.
    let filled = fill_new(file, bytes, executable);
    if filled.is_err() {
        #[cfg(test)]
        run_temp_hook(&AFTER_FILL_FAILED, name);
        tracing::warn!(temp = %name, "changes: Revert kept its temporary file after a failed write");
    }
    filled.map(|()| Created {
        identity,
        len: bytes.len() as u64,
        sha256: Created::digest(bytes),
    })
}

fn fill_new(mut file: std::fs::File, bytes: &[u8], executable: bool) -> std::io::Result<()> {
    use std::io::Write as _;
    #[cfg(test)]
    if FAIL_FILL.with(std::cell::Cell::get) {
        return Err(std::io::Error::other("injected failure after create"));
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(if executable {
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

#[cfg(test)]
#[path = "files_failed_fill_tests.rs"]
mod failed_fill_tests;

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
