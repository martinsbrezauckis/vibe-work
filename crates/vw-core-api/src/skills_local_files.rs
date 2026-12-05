//! Bounded file review before native skill deletion and the shared chat reload predicate.
//! Depends on ordinary filesystem metadata and SHA-256; called by `skills_local` only.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};
use walkdir::WalkDir;

use crate::error::{CoreError, ErrorCode};

const MAX_ENTRIES: usize = 1_000;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Identity of the entry a path names, not of what a link there points to (the review must notice a folder that
/// was swapped for a link).
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct FileIdentity(u64, u64);

/// Windows form: the volume and file index of the entry itself, read through a handle opened without following a
/// link or junction (std's `MetadataExt` identity fields are not available on stable Rust).
#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
struct FileIdentity(vw_platform::final_path::FileIdentity);

impl FileIdentity {
    #[cfg(unix)]
    fn of(path: &Path) -> Result<Self, CoreError> {
        use std::os::unix::fs::MetadataExt as _;
        let meta = path.symlink_metadata().map_err(|_| stale())?;
        Ok(Self(meta.dev(), meta.ino()))
    }

    #[cfg(windows)]
    fn of(path: &Path) -> Result<Self, CoreError> {
        let entry = vw_platform::final_path::open_metadata_no_follow(path).map_err(|_| stale())?;
        let (identity, _links) = vw_platform::final_path::identity(&entry).map_err(|_| stale())?;
        Ok(Self(identity))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Snapshot {
    entries: BTreeMap<PathBuf, (bool, [u8; 32])>,
    pub(super) other_files: usize,
    directory: FileIdentity,
    parent: FileIdentity,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DeleteReview {
    Ordinary(Snapshot),
    #[cfg(unix)]
    Linked(LinkIdentity),
}

impl DeleteReview {
    pub(super) fn other_files(&self) -> usize {
        match self {
            Self::Ordinary(snapshot) => snapshot.other_files,
            #[cfg(unix)]
            Self::Linked(_) => 0,
        }
    }

    pub(super) fn linked_target(&self) -> Option<String> {
        match self {
            Self::Ordinary(_) => None,
            #[cfg(unix)]
            Self::Linked(link) => Some(link.target.to_string_lossy().into_owned()),
        }
    }
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
pub(super) struct LinkIdentity {
    raw_target: PathBuf,
    target: PathBuf,
    link_device: u64,
    link_inode: u64,
    link_ctime: (i64, i64),
    target_device: u64,
    target_inode: u64,
    parent: FileIdentity,
}

#[cfg(unix)]
fn link_identity(path: &Path) -> Result<LinkIdentity, CoreError> {
    use std::os::unix::fs::MetadataExt as _;

    let link = path
        .symlink_metadata()
        .map_err(|_| denied("This linked skill changed. Load it again."))?;
    if !link.file_type().is_symlink() {
        return Err(denied("This linked skill changed. Load it again."));
    }
    let raw_target = path
        .read_link()
        .map_err(|_| denied("This linked skill could not be verified."))?;
    let target = path
        .canonicalize()
        .map_err(|_| denied("This linked skill's target could not be verified."))?;
    let target_meta = target
        .metadata()
        .map_err(|_| denied("This linked skill's target could not be verified."))?;
    if !target_meta.is_dir() {
        return Err(denied("This linked skill's target is not a folder."));
    }
    Ok(LinkIdentity {
        raw_target,
        target,
        link_device: link.dev(),
        link_inode: link.ino(),
        link_ctime: (link.ctime(), link.ctime_nsec()),
        target_device: target_meta.dev(),
        target_inode: target_meta.ino(),
        parent: FileIdentity::of(path.parent().ok_or_else(stale)?)?,
    })
}

#[cfg(windows)]
fn link_like(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn link_like(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

pub(super) fn delete_review(path: &Path, personal: bool) -> Result<DeleteReview, CoreError> {
    let meta = path
        .symlink_metadata()
        .map_err(|_| denied("This skill folder is no longer available. Load it again."))?;
    if link_like(&meta) {
        if !personal {
            return Err(denied(
                "Delete this linked project skill in its own folder.",
            ));
        }
        #[cfg(unix)]
        return Ok(DeleteReview::Linked(link_identity(path)?));
        #[cfg(not(unix))]
        return Err(denied(
            "This linked skill cannot be verified here. Delete it in its own folder.",
        ));
    }
    snapshot(path).map(DeleteReview::Ordinary)
}

fn denied(reason: &'static str) -> CoreError {
    CoreError::new(ErrorCode::Denied, reason)
}

fn stale() -> CoreError {
    CoreError::new(
        ErrorCode::Stale,
        "The skill folder changed after review. Load it again.",
    )
}

fn hash_bounded(mut reader: impl Read, remaining: u64) -> Result<([u8; 32], u64), CoreError> {
    let mut hasher = Sha256::new();
    let mut actual_bytes = 0_u64;
    let mut chunk = [0_u8; 16 * 1024];
    loop {
        let count = reader
            .read(&mut chunk)
            .map_err(|_| denied("The skill's files could not be reviewed. Nothing was deleted."))?;
        if count == 0 {
            break;
        }
        actual_bytes = actual_bytes
            .checked_add(count as u64)
            .filter(|bytes| *bytes <= remaining)
            .ok_or_else(|| {
                denied("This skill has too much file data to review here. Edit it in its folder.")
            })?;
        hasher.update(&chunk[..count]);
    }
    Ok((hasher.finalize().into(), actual_bytes))
}

#[cfg(windows)]
fn is_hard_linked(path: &Path, meta: &std::fs::Metadata) -> Result<bool, CoreError> {
    if !meta.is_file() {
        return Ok(false);
    }
    let entry = vw_platform::final_path::open_metadata_no_follow(path).map_err(|_| {
        denied("The skill's files could not be checked here. Open it in its folder.")
    })?;
    let (_identity, links) = vw_platform::final_path::identity(&entry).map_err(|_| {
        denied("The skill's files could not be checked here. Open it in its folder.")
    })?;
    Ok(links != 1)
}

#[cfg(unix)]
#[allow(
    clippy::unnecessary_wraps,
    reason = "Windows link inspection opens handle metadata and may fail"
)]
fn is_hard_linked(_path: &Path, meta: &std::fs::Metadata) -> Result<bool, CoreError> {
    use std::os::unix::fs::MetadataExt as _;
    Ok(meta.is_file() && meta.nlink() != 1)
}

#[cfg(not(any(unix, windows)))]
#[allow(
    clippy::unnecessary_wraps,
    reason = "Windows link inspection opens handle metadata and may fail"
)]
fn is_hard_linked(_path: &Path, _meta: &std::fs::Metadata) -> Result<bool, CoreError> {
    Ok(false)
}

pub(super) fn single_segment(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

pub(super) fn skill_candidate(path: &Path) -> bool {
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    if link_like(&meta) {
        return path.join("SKILL.md").symlink_metadata().is_ok() || path.join("SKILL.md").is_file();
    }
    meta.is_dir() && path.join("SKILL.md").symlink_metadata().is_ok()
}

pub(super) fn read_review(path: &Path) -> Result<(), CoreError> {
    ordinary_skill_folder(path)?;
    let skill_md = path.join("SKILL.md");
    let skill_meta = skill_md
        .symlink_metadata()
        .map_err(|_| denied("This skill has no SKILL.md to show in the editor."))?;
    if link_like(&skill_meta) || !skill_meta.is_file() || is_hard_linked(&skill_md, &skill_meta)? {
        return Err(denied(
            "This skill's SKILL.md is linked to another file. Edit it in its own folder.",
        ));
    }
    if skill_meta.len() > MAX_BYTES {
        return Err(denied(
            "This skill has too much file data to show in the editor. Open it in its folder.",
        ));
    }
    let (mut entries, mut bytes) = (0_usize, 0_u64);
    for entry in WalkDir::new(path).min_depth(1).follow_links(false) {
        let entry = entry.map_err(|_| {
            denied("The skill's files could not be checked here. Open it in its folder.")
        })?;
        entries += 1;
        if entries > MAX_ENTRIES {
            return Err(denied(
                "This skill has too many files to show in the editor. Open it in its folder.",
            ));
        }
        let meta = entry.path().symlink_metadata().map_err(|_| {
            denied("The skill's files could not be checked here. Open it in its folder.")
        })?;
        if link_like(&meta) || !meta.is_file() {
            continue;
        }
        if is_hard_linked(entry.path(), &meta)? {
            return Err(denied(
                "This skill contains a linked file and cannot open in the editor. Open it in its folder.",
            ));
        }
        bytes = bytes
            .checked_add(meta.len())
            .filter(|total| *total <= MAX_BYTES)
            .ok_or_else(|| {
                denied(
                    "This skill has too much file data to show in the editor. Open it in its folder.",
                )
            })?;
    }
    Ok(())
}

pub(super) fn ordinary_skill_folder(path: &Path) -> Result<(), CoreError> {
    let meta = path
        .symlink_metadata()
        .map_err(|_| denied("This skill folder is no longer available. Load it again."))?;
    if link_like(&meta) {
        return Err(denied("Edit this linked skill in its target folder."));
    }
    if !meta.is_dir() {
        return Err(denied(
            "This skill is not an ordinary folder. Load it again.",
        ));
    }
    Ok(())
}

pub(super) fn snapshot(path: &Path) -> Result<Snapshot, CoreError> {
    ordinary_skill_folder(path)?;
    let mut entries = BTreeMap::new();
    let (mut bytes, mut other_files) = (0_u64, 0_usize);
    for entry in WalkDir::new(path).min_depth(1).follow_links(false) {
        let entry = entry
            .map_err(|_| denied("The skill's files could not be reviewed. Nothing was deleted."))?;
        if entries.len() >= MAX_ENTRIES {
            return Err(denied(
                "This skill has too many files to review here. Edit it in its folder.",
            ));
        }
        let relative = entry
            .path()
            .strip_prefix(path)
            .map_err(|_| denied("The skill's files could not be reviewed. Nothing was deleted."))?
            .to_path_buf();
        let meta = entry
            .path()
            .symlink_metadata()
            .map_err(|_| denied("The skill's files could not be reviewed. Nothing was deleted."))?;
        if link_like(&meta) {
            return Err(denied(
                "This skill contains a linked file. Delete it in its folder.",
            ));
        }
        if meta.is_dir() {
            entries.insert(relative, (true, [0_u8; 32]));
            continue;
        }
        if !meta.is_file() {
            return Err(denied(
                "This skill contains a file the app cannot review. Nothing was deleted.",
            ));
        }
        if meta.len() > MAX_BYTES.saturating_sub(bytes) {
            return Err(denied(
                "This skill has too much file data to review here. Edit it in its folder.",
            ));
        }
        let reader = BufReader::new(File::open(entry.path()).map_err(|_| {
            denied("The skill's files could not be reviewed. Nothing was deleted.")
        })?);
        let (digest, actual) = hash_bounded(reader, MAX_BYTES - bytes)?;
        bytes += actual;
        if relative != Path::new("SKILL.md") {
            other_files += 1;
        }
        entries.insert(relative, (false, digest));
    }
    if !entries.contains_key(Path::new("SKILL.md")) {
        return Err(denied(
            "This skill has no SKILL.md to review. Nothing was deleted.",
        ));
    }
    Ok(Snapshot {
        entries,
        other_files,
        directory: FileIdentity::of(path)?,
        parent: FileIdentity::of(path.parent().ok_or_else(stale)?)?,
    })
}

pub(super) fn never_used(shared: &crate::core::Shared, id: &str) -> bool {
    shared.store.view(id).is_some_and(|view| {
        let state = &view.state;
        let status = state
            .pointer("/session/status/type")
            .or_else(|| state.pointer("/session/status"))
            .and_then(serde_json::Value::as_str);
        let empty = |pointer: &str| {
            state
                .pointer(pointer)
                .and_then(serde_json::Value::as_array)
                .is_none_or(Vec::is_empty)
        };
        status == Some("idle") && empty("/turns") && empty("/activeCallbacks")
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn same_bytes_in_a_replacement_skill_folder_are_not_the_reviewed_directory() {
        let area = tempfile::tempdir().unwrap();
        let skill = area.path().join("same-name");
        std::fs::create_dir(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            b"---\nname: same-name\n---\nKeep.\n",
        )
        .unwrap();
        let reviewed = super::delete_review(&skill, false).unwrap();
        std::fs::rename(&skill, area.path().join("reviewed-moved")).unwrap();
        std::fs::create_dir(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            b"---\nname: same-name\n---\nKeep.\n",
        )
        .unwrap();
        assert_ne!(super::delete_review(&skill, false).unwrap(), reviewed);
    }

    #[test]
    fn reader_growth_past_remaining_budget_is_refused() {
        let reader = std::io::Cursor::new(vec![b'x'; 9]);
        assert!(super::hash_bounded(reader, 8).is_err());
    }
}
