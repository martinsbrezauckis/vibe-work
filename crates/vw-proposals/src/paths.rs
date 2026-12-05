//! One handle-anchored no-follow path pass at capture, repeated at preflight and final mutation.
//! Uses Path components, cap-std directory handles, symlink checks, and file identity verification.

use std::ffi::{OsStr, OsString};
use std::fs::{File, Permissions};
use std::io;
use std::path::{Component, Path, PathBuf};

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, OpenOptions};
use vw_platform::final_path::{FileIdentity, identity};
use vw_platform::link_entry::is_link;

use crate::Error;

pub(crate) struct InspectedDir {
    pub(crate) dir: Dir,
    pub(crate) identity: FileIdentity,
}

pub(crate) struct CheckedStep {
    pub(crate) name: OsString,
    pub(crate) opened: InspectedDir,
}

pub(crate) struct CheckedRoot {
    volume: InspectedDir,
    parents: Vec<CheckedStep>,
    resolved_path: PathBuf,
}

impl CheckedRoot {
    pub(crate) fn opened(&self) -> &InspectedDir {
        self.parents
            .last()
            .map_or(&self.volume, |step| &step.opened)
    }

    pub(crate) fn verify(&self, path: &Path) -> Result<(), Error> {
        verify_parents(&self.volume, &self.parents, path).map(|_| ())
    }
}

pub(crate) enum LeafState {
    Missing,
    Regular {
        file: File,
        permissions: Permissions,
        identity: FileIdentity,
    },
    Other,
}

pub(crate) struct CheckedTarget {
    pub(crate) existing_parents: Vec<CheckedStep>,
    pub(crate) missing_parents: Vec<OsString>,
    pub(crate) leaf: OsString,
    pub(crate) leaf_state: LeafState,
}

pub(crate) fn normalize(path: &Path) -> Result<PathBuf, Error> {
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => relative.push(part),
            Component::CurDir => {}
            _ => return Err(Error::InvalidPath { path: path.into() }),
        }
    }
    if relative.as_os_str().is_empty() || relative.to_str().is_none() {
        return Err(Error::InvalidPath { path: path.into() });
    }
    Ok(relative)
}

pub(crate) fn absolute_root(root: &Path) -> Result<PathBuf, Error> {
    if root.is_absolute() {
        Ok(root.to_owned())
    } else {
        Ok(std::env::current_dir()
            .map_err(|error| Error::io(root, error))?
            .join(root))
    }
}

#[cfg(unix)]
fn is_symlink_error(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ELOOP)
}

#[cfg(not(unix))]
fn is_symlink_error(_error: &io::Error) -> bool {
    false
}

fn dir_identity(dir: &Dir, report_path: &Path) -> Result<FileIdentity, Error> {
    let handle = dir
        .try_clone()
        .map_err(|error| Error::io(report_path, error))?
        .into_std_file();
    let metadata = handle
        .metadata()
        .map_err(|error| Error::io(report_path, error))?;
    if is_link(&metadata) {
        return Err(Error::Symlink {
            path: report_path.to_path_buf(),
        });
    }
    if !metadata.is_dir() {
        return Err(Error::WrongType {
            path: report_path.to_path_buf(),
            expected: "directory",
        });
    }
    identity(&handle)
        .map(|(file_identity, _)| file_identity)
        .map_err(|error| Error::io(report_path, error))
}

/// Opens the root by walking from the volume handle. A system-controlled alias above
/// the root (such as macOS /var) is resolved from its held parent, then walked again.
pub(crate) fn open_root(root: &Path) -> Result<CheckedRoot, Error> {
    walk_root(root, 0)
}

fn walk_root(root: &Path, followed: usize) -> Result<CheckedRoot, Error> {
    let mut ancestors: Vec<_> = root.ancestors().collect();
    let volume_path = ancestors.pop().ok_or_else(|| Error::InvalidPath {
        path: root.to_path_buf(),
    })?;
    let dir = Dir::open_ambient_dir(volume_path, cap_std::ambient_authority())
        .map_err(|error| Error::io(root, error))?;
    let mut checked = CheckedRoot {
        volume: inspected_dir(dir, root)?,
        parents: Vec::with_capacity(ancestors.len()),
        resolved_path: volume_path.to_owned(),
    };
    for ancestor in ancestors.into_iter().rev() {
        let Some(component) = ancestor.components().next_back() else {
            return Err(Error::InvalidPath {
                path: root.to_path_buf(),
            });
        };
        if component == Component::ParentDir {
            checked.parents.pop();
            checked.resolved_path.pop();
            continue;
        }
        let Component::Normal(name) = component else {
            return Err(Error::InvalidPath {
                path: root.to_path_buf(),
            });
        };
        match open_child_dir_nofollow(&checked.opened().dir, name, ancestor) {
            Ok(opened) => {
                checked.parents.push(CheckedStep {
                    name: name.to_os_string(),
                    opened,
                });
                checked.resolved_path.push(name);
            }
            Err(error @ Error::Symlink { .. }) if ancestor != root && followed < 16 => {
                #[cfg(unix)]
                let destination =
                    system_link(&checked, name).map_err(|error| Error::io(ancestor, error))?;
                #[cfg(not(unix))]
                let destination: Option<PathBuf> = None;
                let Some(destination) = destination else {
                    return Err(error);
                };
                checked = walk_root(&destination, followed + 1)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(checked)
}

#[cfg(unix)]
fn system_link(root: &CheckedRoot, name: &OsStr) -> io::Result<Option<PathBuf>> {
    use cap_std::fs::MetadataExt as _;
    let parent = &root.opened().dir;
    let metadata = parent.symlink_metadata(name)?;
    if !metadata.file_type().is_symlink() || metadata.uid() != 0 {
        return Ok(None);
    }
    for dir in std::iter::once(&root.volume).chain(root.parents.iter().map(|step| &step.opened)) {
        let metadata = dir.dir.dir_metadata()?;
        if metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            return Ok(None);
        }
    }
    Ok(Some(
        root.resolved_path.join(parent.read_link_contents(name)?),
    ))
}

pub(crate) fn verify_parents<'a>(
    mut parent: &'a InspectedDir,
    children: &'a [CheckedStep],
    path: &Path,
) -> Result<&'a InspectedDir, Error> {
    for child in children {
        let named = open_child_dir_nofollow(&parent.dir, &child.name, path)?;
        if named.identity != child.opened.identity {
            return Err(Error::Stale {
                path: path.to_path_buf(),
            });
        }
        parent = &child.opened;
    }
    Ok(parent)
}

pub(crate) fn open_child_dir_nofollow(
    parent: &Dir,
    name: &OsStr,
    report_path: &Path,
) -> Result<InspectedDir, Error> {
    let metadata = parent
        .symlink_metadata(name)
        .map_err(|error| Error::io(report_path, error))?;
    if metadata.file_type().is_symlink() {
        return Err(Error::Symlink {
            path: report_path.to_path_buf(),
        });
    }
    if !metadata.is_dir() {
        return Err(Error::WrongType {
            path: report_path.to_path_buf(),
            expected: "directory",
        });
    }
    let dir = parent.open_dir_nofollow(name).map_err(|error| {
        if is_symlink_error(&error) {
            Error::Symlink {
                path: report_path.to_path_buf(),
            }
        } else {
            Error::io(report_path, error)
        }
    })?;
    inspected_dir(dir, report_path)
}

pub(crate) fn inspected_dir(dir: Dir, path: &Path) -> Result<InspectedDir, Error> {
    let identity = dir_identity(&dir, path)?;
    Ok(InspectedDir { dir, identity })
}

fn open_regular_nofollow(
    parent: &Dir,
    name: &OsStr,
    report_path: &Path,
) -> Result<(File, Permissions, FileIdentity), Error> {
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    // A regular file can turn into a FIFO between the metadata check and open.
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let opened = parent
        .open_with(name, &options)
        .map_err(|error| {
            if is_symlink_error(&error) {
                Error::Symlink {
                    path: report_path.to_path_buf(),
                }
            } else {
                Error::io(report_path, error)
            }
        })?
        .into_std();
    let metadata = opened
        .metadata()
        .map_err(|error| Error::io(report_path, error))?;
    if is_link(&metadata) {
        return Err(Error::Symlink {
            path: report_path.to_path_buf(),
        });
    }
    if !metadata.is_file() {
        return Err(Error::WrongType {
            path: report_path.to_path_buf(),
            expected: "regular file",
        });
    }
    let (file_identity, _) = identity(&opened).map_err(|error| Error::io(report_path, error))?;
    Ok((opened, metadata.permissions(), file_identity))
}

pub(crate) fn inspect_leaf_state(
    parent: &Dir,
    leaf: &OsStr,
    report_path: &Path,
) -> Result<LeafState, Error> {
    let metadata = match parent.symlink_metadata(leaf) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(LeafState::Missing),
        Err(error) => return Err(Error::io(report_path, error)),
    };
    if metadata.file_type().is_symlink() {
        return Err(Error::Symlink {
            path: report_path.to_path_buf(),
        });
    }
    if !metadata.is_file() {
        if cfg!(windows) && metadata.is_dir() {
            let _ = open_child_dir_nofollow(parent, leaf, report_path)?;
        }
        return Ok(LeafState::Other);
    }
    let (file, permissions, file_identity) = open_regular_nofollow(parent, leaf, report_path)?;
    Ok(LeafState::Regular {
        file,
        permissions,
        identity: file_identity,
    })
}

fn split_relative(relative: &Path) -> Result<(Vec<&OsStr>, &OsStr), Error> {
    let mut components: Vec<&OsStr> = relative
        .components()
        .map(std::path::Component::as_os_str)
        .collect();
    let leaf = components.pop().ok_or_else(|| Error::InvalidPath {
        path: relative.to_path_buf(),
    })?;
    Ok((components, leaf))
}

pub(crate) fn inspect_target(
    root_dir: &Dir,
    relative: &Path,
    allow_missing: bool,
) -> Result<CheckedTarget, Error> {
    let (parent_components, leaf) = split_relative(relative)?;
    let mut existing_parents: Vec<CheckedStep> = Vec::with_capacity(parent_components.len());
    let mut missing_parents = Vec::new();
    let mut iter = parent_components.into_iter();
    while let Some(component) = iter.next() {
        let current = existing_parents
            .last()
            .map_or(root_dir, |step| &step.opened.dir);
        match open_child_dir_nofollow(current, component, relative) {
            Ok(inspected) => {
                existing_parents.push(CheckedStep {
                    name: component.to_os_string(),
                    opened: inspected,
                });
            }
            Err(Error::Io { source, .. })
                if allow_missing && source.kind() == io::ErrorKind::NotFound =>
            {
                missing_parents.push(component.to_os_string());
                missing_parents.extend(iter.map(OsStr::to_os_string));
                return Ok(CheckedTarget {
                    existing_parents,
                    missing_parents,
                    leaf: leaf.to_os_string(),
                    leaf_state: LeafState::Missing,
                });
            }
            Err(error) => return Err(error),
        }
    }
    let current = existing_parents
        .last()
        .map_or(root_dir, |step| &step.opened.dir);
    let leaf_state = inspect_leaf_state(current, leaf, relative)?;
    Ok(CheckedTarget {
        existing_parents,
        missing_parents,
        leaf: leaf.to_os_string(),
        leaf_state,
    })
}
