//! Hash regular files from checked directory and file handles, then import bounded byte batches.
//! Called by `worktree::scan`; no Git process opens a working-tree file.
use std::io::{Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::fs::OpenOptions;
#[cfg(unix)]
use cap_std::fs::OpenOptionsExt as _;

#[cfg(test)]
use super::{AFTER_GIT_HASH, BEFORE_HASH};
use super::{Compare, LARGE_UNTRACKED, LargeFile, Scan, file_mode};
use crate::error::ChangesError;
use crate::git::InputSegment;
use crate::objects::{BlobInput, Entries, Entry, blob_id, import_blobs};
use crate::paths;
use crate::repo::Repo;
use crate::statcache::{Stat, StatCache};

pub(super) type Pending = (Vec<u8>, PathBuf, Stat, &'static str, Option<(u64, u64)>);

struct Stored {
    item: Pending,
    content: Content,
    len: u64,
    blob_id: String,
    sha256: String,
}

enum Content {
    Memory(Vec<u8>),
    Spool(Spool),
}

/// A private unnamed snapshot of a large held file, closed after the Git writer finishes.
struct Spool {
    file: Option<std::fs::File>,
}

impl Spool {
    fn create() -> Result<Self, ChangesError> {
        let file = tempfile::tempfile()
            .map_err(|error| ChangesError::io("create", std::env::temp_dir(), error))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|error| ChangesError::io("create", std::env::temp_dir(), error))?;
        }
        Ok(Self { file: Some(file) })
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), ChangesError> {
        let Some(file) = self.file.as_mut() else {
            return Err(ChangesError::Stale {
                path: std::env::temp_dir().display().to_string(),
            });
        };
        file.write_all(bytes)
            .map_err(|error| ChangesError::io("write", std::env::temp_dir(), error))
    }

    fn reader(&self) -> Result<std::fs::File, ChangesError> {
        let Some(file) = self.file.as_ref() else {
            return Err(ChangesError::Stale {
                path: std::env::temp_dir().display().to_string(),
            });
        };
        let mut reader = file
            .try_clone()
            .map_err(|error| ChangesError::io("clone", std::env::temp_dir(), error))?;
        reader
            .seek(std::io::SeekFrom::Start(0))
            .map_err(|error| ChangesError::io("seek", std::env::temp_dir(), error))?;
        Ok(reader)
    }
}

/// Copies one large file from its held handle without retaining its bytes in memory.
fn spool_large(
    file: &mut std::fs::File,
    expected: u64,
    format: &str,
    path: &Path,
) -> Result<(Content, u64, String, String), ChangesError> {
    use sha1::Digest as _;
    let mut spool = Spool::create()?;
    let mut working = sha2::Sha256::new();
    let mut git_sha1 = sha1::Sha1::new();
    let mut git_sha256 = sha2::Sha256::new();
    let header = format!("blob {expected}\0");
    git_sha1.update(header.as_bytes());
    git_sha256.update(header.as_bytes());
    let mut chunk = vec![0_u8; 1 << 20].into_boxed_slice();
    let mut len = 0_u64;
    loop {
        let read = file
            .read(&mut chunk)
            .map_err(|error| ChangesError::io("read", path, error))?;
        if read == 0 {
            break;
        }
        let bytes = &chunk[..read];
        spool.write(bytes)?;
        working.update(bytes);
        git_sha1.update(bytes);
        git_sha256.update(bytes);
        len = len.saturating_add(read as u64);
    }
    let id = if format == "sha256" {
        hex::encode(git_sha256.finalize())
    } else {
        hex::encode(git_sha1.finalize())
    };
    Ok((
        Content::Spool(spool),
        len,
        hex::encode(working.finalize()),
        id,
    ))
}

pub(super) struct HashWork {
    pub(super) root_identity: (u64, u64),
    pub(super) items: Vec<Pending>,
}

pub(super) fn scan_root_identity(repo: &Repo) -> Result<(u64, u64), ChangesError> {
    crate::origin::probe(&repo.root)
        .map(|p| p.id)
        .ok_or_else(|| ChangesError::Stale {
            path: repo.root.display().to_string(),
        })
}

/// Replaces the id of every tracked file git would call unchanged against its baseline blob by that blob's
/// id. When git cannot answer, nothing is replaced (every such file stays listed).
fn same_as_git(
    repo: &Repo,
    list_index: &Path,
    base: &Entries,
    hashed: &[Stored],
    ids: &mut [String],
) {
    let mut at = Vec::new();
    let mut candidates = Vec::new();
    for (i, stored) in hashed.iter().enumerate() {
        let rel = &stored.item.0;
        let Content::Memory(bytes) = &stored.content else {
            // Git's built-in line-ending comparison already skips files over 64 MiB.
            continue;
        };
        if let Some(entry) = base.get(rel)
            && entry.mode != "120000"
            && entry.id != ids[i]
        {
            at.push(i);
            candidates.push(crate::eol::Candidate {
                rel: rel.clone(),
                bytes,
                base_id: entry.id.clone(),
            });
        }
    }
    match crate::eol::git_equal(repo, list_index, &candidates) {
        Ok(equal) => {
            for (i, candidate) in at.into_iter().zip(candidates) {
                if equal.contains(&candidate.rel) {
                    ids[i] = candidate.base_id;
                }
            }
        }
        // Listed is the safe direction (a removal asks about every listed file): no note, which the
        // inspection would turn into a blocker.
        Err(error) => {
            tracing::warn!(%error, "changes: line endings compared byte for byte");
        }
    }
}

/// Identity recorded beside the walk's stat, including the Windows file ID.
#[cfg_attr(unix, allow(clippy::unnecessary_wraps))]
pub(super) fn walked_identity(stat: &Stat, full: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        let _ = full;
        Some((stat.dev, stat.ino))
    }
    #[cfg(not(unix))]
    {
        let _ = stat;
        crate::origin::probe(full).map(|p| p.id)
    }
}

/// The directory walk and leaf open never follow a substituted parent or leaf.
/// No byte reaches Git until the opened handle and the path still match the walk.
fn read_walked(
    root: &crate::files::CheckedRoot,
    item: &Pending,
    repo: &Repo,
) -> Result<Option<Stored>, ChangesError> {
    let (rel, full, stat, _, walked) = item;
    let Some(walked) = walked else {
        return Ok(None);
    };
    let Ok((dir, leaf)) = crate::files::parent(root, rel, false) else {
        return Ok(None);
    };
    let Ok(named) = dir.symlink_metadata(&leaf) else {
        return Ok(None);
    };
    if !named.is_file() {
        return Ok(None);
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let Ok(opened) = dir.open_with(&leaf, &options) else {
        return Ok(None);
    };
    let mut file = opened.into_std();
    let before = file
        .metadata()
        .map_err(|e| ChangesError::io("read", full, e))?;
    if crate::read_fixed::validate_regular_metadata(&before).is_err()
        || Stat::of(&before) != *stat
        || vw_platform::final_path::identity(&file)
            .map(|(id, _)| id.components())
            .ok()
            != Some(*walked)
    {
        return Ok(None);
    }
    let (content, len, sha256, local_id) = if before.len() > 64 << 20 {
        spool_large(&mut file, before.len(), &repo.object_format, full)?
    } else {
        let mut bytes = Vec::with_capacity(usize::try_from(before.len().min(8 << 20)).unwrap_or(0));
        file.read_to_end(&mut bytes)
            .map_err(|e| ChangesError::io("read", full, e))?;
        let len = bytes.len() as u64;
        let sha256 = crate::files::sha256_bytes(&bytes);
        let local_id = blob_id(&repo.object_format, &bytes);
        (Content::Memory(bytes), len, sha256, local_id)
    };
    #[cfg(test)]
    AFTER_GIT_HASH.with(|hook| {
        if let Some(run) = hook.borrow_mut().take() {
            run();
        }
    });
    let after = file
        .metadata()
        .map_err(|e| ChangesError::io("read", full, e))?;
    if Stat::of(&after) != *stat
        || len != stat.len
        || crate::paths::has_symlinked_parent(&repo.root, full)
        || std::fs::symlink_metadata(full)
            .map(|meta| Stat::of(&meta))
            .ok()
            != Some(stat.clone())
        || crate::origin::probe(full).map(|p| p.id) != Some(*walked)
    {
        return Ok(None);
    }
    Ok(Some(Stored {
        item: item.clone(),
        content,
        len,
        blob_id: local_id,
        sha256,
    }))
}

/// Each call sends one bounded batch to one Git process. Line-ending comparison uses these same bytes.
fn store_batch(
    repo: &Repo,
    list_index: &Path,
    base: &Entries,
    cache: &mut StatCache,
    compare: Compare,
    batch: &mut Vec<Stored>,
    scan: &mut Scan,
) -> Result<(), ChangesError> {
    if batch.is_empty() {
        return Ok(());
    }
    let local_ids: Vec<String> = batch.iter().map(|stored| stored.blob_id.clone()).collect();
    let mut as_git = local_ids.clone();
    if compare == Compare::AsGit {
        same_as_git(repo, list_index, base, batch, &mut as_git);
    }
    let mut blobs = Vec::with_capacity(batch.len());
    for stored in batch.iter_mut() {
        let body = match &mut stored.content {
            Content::Memory(bytes) => InputSegment::Bytes(std::mem::take(bytes)),
            Content::Spool(spool) => InputSegment::File(spool.reader()?, stored.len),
        };
        blobs.push(BlobInput {
            len: stored.len,
            id: stored.blob_id.clone(),
            body,
        });
    }
    let mut ids = import_blobs(repo, list_index, blobs)?;
    for ((id, local), compared) in ids.iter_mut().zip(local_ids).zip(as_git) {
        if compared != local {
            *id = compared;
        }
    }
    for (stored, id) in batch.drain(..).zip(ids) {
        let (rel, _, stat, mode, _) = stored.item;
        cache.put(
            paths::display(&rel),
            stat,
            mode.into(),
            id.clone(),
            stored.sha256.clone(),
        );
        scan.entries.insert(
            rel.clone(),
            Entry {
                mode: mode.into(),
                id,
            },
        );
        scan.digests.insert(rel, stored.sha256);
    }
    Ok(())
}

pub(super) fn hash_pending(
    repo: &Repo,
    list_index: &Path,
    base: &Entries,
    cache: &mut StatCache,
    compare: Compare,
    work: HashWork,
    scan: &mut Scan,
) -> Result<(), ChangesError> {
    let root = crate::files::CheckedRoot::open(&repo.root, work.root_identity)?;
    let mut work = work.items;
    for attempt in 0..2 {
        #[cfg(test)]
        BEFORE_HASH.with(|hook| {
            if let Some(run) = hook.borrow_mut().take() {
                run();
            }
        });
        let mut moved = Vec::new();
        let mut batch = Vec::new();
        let mut batch_bytes = 0_u64;
        for item in work {
            match read_walked(&root, &item, repo)? {
                Some(stored) => {
                    batch_bytes = batch_bytes.saturating_add(stored.len);
                    batch.push(stored);
                    if batch.len() >= 2000 || batch_bytes >= 64 << 20 {
                        store_batch(repo, list_index, base, cache, compare, &mut batch, scan)?;
                        batch_bytes = 0;
                    }
                }
                None => moved.push(item),
            }
        }
        store_batch(repo, list_index, base, cache, compare, &mut batch, scan)?;
        if moved.is_empty() {
            return Ok(());
        }
        if attempt == 1 {
            return Err(ChangesError::Stale {
                path: paths::display(&moved[0].0),
            });
        }
        work = Vec::new();
        for (rel, full, _, _, _) in moved {
            if paths::has_symlinked_parent(&repo.root, &full) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&full) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let stat = Stat::of(&meta);
            let tracked = base.get(&rel);
            if tracked.is_none() && meta.len() > LARGE_UNTRACKED {
                scan.large.push(LargeFile {
                    raw: rel.clone(),
                    path: paths::display(&rel),
                    size: meta.len(),
                    modified_ms: u64::try_from(stat.mtime_ns / 1_000_000).unwrap_or(u64::MAX),
                    id: crate::origin::probe(&full).map(|p| p.id),
                });
                continue;
            }
            let mode = file_mode(&meta, tracked);
            let identity = walked_identity(&stat, &full);
            work.push((rel, full, stat, mode, identity));
        }
        if work.is_empty() {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod spool_tests {
    use super::Spool;

    #[test]
    fn held_spool_has_no_name_in_the_temp_directory() {
        let prefix = format!("vw-walked-{}-", std::process::id());
        let named = || {
            std::fs::read_dir(std::env::temp_dir())
                .expect("temporary directory")
                .filter_map(Result::ok)
                .map(|entry| entry.file_name())
                .filter(|name| name.to_string_lossy().starts_with(&prefix))
                .collect::<std::collections::HashSet<_>>()
        };
        let before = named();
        let spool = Spool::create().expect("create spool");
        let during = named();
        drop(spool);
        assert_eq!(during, before, "spool exposed a named temporary file");
    }

    #[cfg(unix)]
    #[test]
    fn held_spool_is_owner_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let spool = Spool::create().expect("create spool");
        let mode = spool
            .file
            .as_ref()
            .expect("held spool")
            .metadata()
            .expect("spool metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "spool was accessible to other users");
    }
}
