//! Refuse link-like local skill roots and hard-linked skill files before Vibe writes.
//! This is editor hygiene, not an action-bound filesystem sandbox.

use std::io;
use std::path::{Path, PathBuf};

use cap_fs_ext::{FollowSymlinks, MetadataExt as _, OpenOptionsFollowExt};
use cap_std::fs::{Dir, OpenOptions};

use crate::error::{CoreError, ErrorCode};

fn refused() -> CoreError {
    CoreError::new(
        ErrorCode::Denied,
        "This skill folder is linked or mounted. Edit it in its own folder.",
    )
}

const MAX_ENTRIES: usize = 1_000;

fn linked_asset() -> CoreError {
    CoreError::new(
        ErrorCode::Denied,
        "This skill contains a linked file. Edit it in its own folder.",
    )
}

fn check_tree(dir: &Dir, seen: &mut usize) -> Result<(), CoreError> {
    let entries = dir.entries().map_err(|_| linked_asset())?;
    for entry in entries {
        *seen += 1;
        if *seen > MAX_ENTRIES {
            return Err(CoreError::new(
                ErrorCode::Denied,
                "This skill has too many files to check here. Edit it in its own folder.",
            ));
        }
        let entry = entry.map_err(|_| linked_asset())?;
        let name = entry.file_name();
        let path = Path::new(&name);
        let meta = dir.symlink_metadata(path).map_err(|_| linked_asset())?;
        crate::session_delete_files::plain(&meta).map_err(|_| linked_asset())?;
        if meta.is_dir() {
            let sub = crate::session_delete_files::child(dir, path).map_err(|_| linked_asset())?;
            check_tree(&sub, seen)?;
        } else if meta.is_file() {
            let mut options = OpenOptions::new();
            options.read(true).follow(FollowSymlinks::No);
            let file = dir.open_with(path, &options).map_err(|_| linked_asset())?;
            let fmeta = file.metadata().map_err(|_| linked_asset())?;
            crate::session_delete_files::plain(&fmeta).map_err(|_| linked_asset())?;
            if !fmeta.is_file() || fmeta.nlink() != 1 {
                return Err(linked_asset());
            }
        } else {
            return Err(linked_asset());
        }
    }
    Ok(())
}

fn linked_file() -> CoreError {
    CoreError::new(
        ErrorCode::Denied,
        "This skill's SKILL.md is linked to another file. Edit it in its own folder.",
    )
}

#[cfg(target_os = "linux")]
fn same_mount(parent: &Dir, child: &Dir) -> bool {
    use rustix::fs::{AtFlags, StatxFlags, statx};
    let mount_id = |dir: &Dir| {
        let stat = statx(dir, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID).ok()?;
        (stat.stx_mask & StatxFlags::MNT_ID.bits() != 0).then_some(stat.stx_mnt_id)
    };
    matches!((mount_id(parent), mount_id(child)), (Some(a), Some(b)) if a == b)
}

#[cfg(not(target_os = "linux"))]
fn same_mount(parent: &Dir, child: &Dir) -> bool {
    match (parent.dir_metadata(), child.dir_metadata()) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

fn step(parent: &Dir, name: &Path, required: bool) -> Result<Option<Dir>, CoreError> {
    let child = match crate::session_delete_files::child(parent, name) {
        Ok(child) => child,
        Err(error) if error.kind() == io::ErrorKind::NotFound && !required => return Ok(None),
        Err(_) => return Err(refused()),
    };
    if !same_mount(parent, &child) {
        return Err(refused());
    }
    Ok(Some(child))
}

fn existing_anchor(base: &Path, required: bool) -> Result<Option<Dir>, CoreError> {
    let mut candidate = base.to_path_buf();
    let mut missing = Vec::<PathBuf>::new();
    let mut dir = loop {
        match crate::session_delete_files::root(&candidate) {
            Ok(dir) => break dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound && !required => {
                let name = candidate.file_name().ok_or_else(refused)?;
                missing.push(PathBuf::from(name));
                candidate = candidate.parent().ok_or_else(refused)?.to_path_buf();
            }
            Err(_) => return Err(refused()),
        }
    };
    for name in missing.into_iter().rev() {
        let Some(next) = step(&dir, &name, false)? else {
            return Ok(None);
        };
        dir = next;
    }
    Ok(Some(dir))
}

pub(super) fn check(root: &Path, existing: Option<&Path>) -> Result<(), CoreError> {
    if root.file_name().is_none_or(|name| name != "skills") {
        return Err(refused());
    }
    let parent = root.parent().ok_or_else(refused)?;
    let two_components = parent
        .file_name()
        .is_some_and(|name| name == ".agents" || name == ".vibe");
    let base = if two_components {
        parent.parent().ok_or_else(refused)?
    } else {
        parent
    };
    let Some(mut dir) = existing_anchor(base, existing.is_some())? else {
        return Ok(());
    };
    if two_components {
        let Some(next) = step(
            &dir,
            Path::new(parent.file_name().ok_or_else(refused)?),
            existing.is_some(),
        )?
        else {
            return Ok(());
        };
        dir = next;
    }
    let Some(next) = step(&dir, Path::new("skills"), existing.is_some())? else {
        return Ok(());
    };
    dir = next;
    let Some(existing) = existing else {
        return Ok(());
    };
    if existing.parent() != Some(root) {
        return Err(refused());
    }
    let name = existing.file_name().ok_or_else(refused)?;
    let skill = step(&dir, Path::new(name), true)?.ok_or_else(refused)?;
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    let file = skill
        .open_with("SKILL.md", &options)
        .map_err(|_| linked_file())?;
    let metadata = file.metadata().map_err(|_| linked_file())?;
    crate::session_delete_files::plain(&metadata).map_err(|_| linked_file())?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(linked_file());
    }
    let mut seen = 0_usize;
    check_tree(&skill, &mut seen)
}
