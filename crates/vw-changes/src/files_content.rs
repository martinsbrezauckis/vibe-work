//! Anchored content identities and digest verification for Revert.

use super::{CheckedRoot, parent};
use crate::error::ChangesError;
use crate::paths;
use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::OpenOptions;
#[cfg(unix)]
use cap_std::fs::OpenOptionsExt as _;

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

pub(crate) fn stream_sha256(file: &mut std::fs::File) -> std::io::Result<String> {
    hash_sha256(file).map(|(_, digest)| digest)
}

pub(crate) fn stream_sha256_bounded(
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
pub(crate) fn stream_id(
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
