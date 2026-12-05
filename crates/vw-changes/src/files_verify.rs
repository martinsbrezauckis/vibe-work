//! Identity, timestamp, and content verification for held working-tree entries.
//!
//! Verifies regular files through the open held handle (and symlinks via anchored directory reads)
//! before Revert performs final placement, deletion, or case-only rename.
//!
//! Depends on: `files`, `objects`, `read_fixed`, `vw_platform::final_path`.
//! Called by: `files_mutate`.

use std::fs::File;
use std::path::Path;

use crate::error::ChangesError;
use crate::files::{Content, sha256_bytes, stream_id, stream_sha256, stream_sha256_bounded};
use crate::model::{ContentKind, FileChange};

use super::{Expected, HeldEntry};

pub(super) fn verify_held_entry(
    dir: &cap_std::fs::Dir,
    held: &mut HeldEntry,
    full: &Path,
    rel: &[u8],
    expected: &Expected<'_>,
) -> Result<bool, ChangesError> {
    let Some(Some(before)) = expected.watch.stamp_for(rel) else {
        return Ok(false);
    };
    let expect_symlink = expected.file.mode.as_deref() == Some("120000");
    if held.is_symlink {
        if !expect_symlink || before.identity != crate::hold_recovery::symlink_identity(held.stat) {
            return Ok(false);
        }
        if held.meta_len != before.len
            || held.meta_modified != before.modified
            || modified_since(held.meta_modified, expected.watch.started())
        {
            return Ok(false);
        }
        return verify_held_symlink(dir, &held.name, full, expected);
    }
    if expect_symlink {
        return Ok(false);
    }
    let Some(file) = held.file.as_mut() else {
        return Ok(false);
    };
    if crate::read_fixed::validate_regular(file).is_err() {
        return Ok(false);
    }
    let (id, _) = vw_platform::final_path::identity(file)
        .map_err(|e| ChangesError::io("identify", full, e))?;
    let file_meta = file
        .metadata()
        .map_err(|e| ChangesError::io("inspect", full, e))?;
    let held_modified = file_meta.modified().ok();
    if before.identity != Some(id.components())
        || file_meta.len() != before.len
        || held_modified != before.modified
        || modified_since(held_modified, expected.watch.started())
    {
        return Ok(false);
    }
    verify_open_file_content(
        file,
        file_meta.len(),
        full,
        expected.object_format,
        expected.file,
    )
}

fn modified_since(
    held_modified: Option<std::time::SystemTime>,
    started: std::time::SystemTime,
) -> bool {
    held_modified.is_some_and(|at| at >= started && at <= std::time::SystemTime::now())
}

#[cfg(any(unix, windows))]
fn verify_held_symlink(
    dir: &cap_std::fs::Dir,
    hold: &str,
    full: &Path,
    expected: &Expected<'_>,
) -> Result<bool, ChangesError> {
    let link = dir
        .read_link_contents(hold)
        .map_err(|e| ChangesError::io("read", full, e))?;
    let bytes = crate::worktree::link_bytes(&link);
    Ok(bytes_match(&bytes, expected.object_format, expected.file))
}

#[cfg(not(any(unix, windows)))]
fn verify_held_symlink(
    _dir: &cap_std::fs::Dir,
    _hold: &str,
    _full: &Path,
    _expected: &Expected<'_>,
) -> Result<bool, ChangesError> {
    Ok(false)
}

fn bytes_match(bytes: &[u8], object_format: &str, file: &FileChange) -> bool {
    if let Some(expected_sha256) = &file.content_sha256 {
        return sha256_bytes(bytes) == *expected_sha256;
    }
    if let Some(blob) = &file.blob {
        return crate::objects::blob_id(object_format, bytes) == *blob;
    }
    true
}

fn verify_open_file_content(
    file: &mut File,
    held_len: u64,
    full: &Path,
    object_format: &str,
    change: &FileChange,
) -> Result<bool, ChangesError> {
    use std::io::Read as _;
    match change.content {
        ContentKind::Text | ContentKind::Binary => {
            let limit = crate::MAX_COMPARE_BYTES as u64;
            let mut bytes = Vec::new();
            file.take(limit + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| ChangesError::io("read", full, e))?;
            if bytes.len() as u64 > limit {
                return Ok(false);
            }
            Ok(bytes_match(&bytes, object_format, change))
        }
        ContentKind::TooLarge => {
            if let Some(expected_sha256) = &change.content_sha256 {
                let actual = stream_sha256(file).map_err(|e| ChangesError::io("read", full, e))?;
                return Ok(actual == *expected_sha256);
            }
            if let Some(blob) = &change.blob {
                let actual = stream_id(file, held_len, object_format)
                    .map_err(|e| ChangesError::io("read", full, e))?;
                return Ok(matches!(actual, Content::Id(id) if id == *blob));
            }
            Ok(true)
        }
        ContentKind::LargeUntracked => {
            let Some(expected_sha256) = &change.content_sha256 else {
                return Ok(false);
            };
            let limit = crate::review::MAX_LARGE_REVERT_BYTES;
            if held_len > limit {
                return Ok(false);
            }
            let actual = stream_sha256_bounded(file, limit)
                .map_err(|e| ChangesError::io("read", full, e))?;
            Ok(matches!(actual, Content::Id(id) if id == *expected_sha256))
        }
        ContentKind::Submodule => Ok(false),
    }
}
