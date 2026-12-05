//! Preflight every reviewed base before writing, then apply in order through checked directory handles.
//! Late conflicts stop the batch and preserve the record of entries already applied.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use cap_std::fs::Dir;
use vw_platform::final_path::{FileIdentity, identity};
use vw_platform::fs_no_replace::{self, EntryStat};

use crate::{ApplyError, Decision, Error, Proposal, Record, Snapshot, Status, hash, paths};
use paths::{CheckedRoot, CheckedStep, CheckedTarget, InspectedDir, LeafState};

struct ApplyContext {
    root: CheckedRoot,
    created: Vec<(FileIdentity, InspectedDir)>,
}

pub(crate) fn run(proposal: &Proposal, decision: Decision) -> Result<Record, ApplyError> {
    run_with(proposal, decision, write)
}

fn run_with(
    proposal: &Proposal,
    decision: Decision,
    mut apply_file: impl FnMut(&mut ApplyContext, &Snapshot, &CheckedTarget) -> Result<(), Error>,
) -> Result<Record, ApplyError> {
    let status = match decision {
        Decision::Approve => Status::Approved,
        Decision::Decline => Status::Declined,
    };
    let mut record = Record::new(proposal, status);
    let result = (|| {
        if decision == Decision::Decline {
            return Ok(());
        }
        let root = paths::open_root(&proposal.root)?;
        if root.opened().identity != proposal.root_identity {
            return Err(Error::OutsideRoot {
                path: proposal.root.clone(),
            });
        }
        let plans = preflight(&root.opened().dir, proposal)?;
        let mut context = ApplyContext {
            root,
            created: Vec::new(),
        };
        for (file, plan) in proposal.files.iter().zip(&plans) {
            apply_file(&mut context, file, plan)?;
            record.applied.push(file.path.clone());
        }
        Ok(())
    })();
    match result {
        Ok(()) => Ok(record),
        Err(error) => {
            record.fail(&error);
            Err(ApplyError {
                error,
                record: Box::new(record),
            })
        }
    }
}

fn stale(path: &Path) -> Error {
    Error::Stale {
        path: path.to_path_buf(),
    }
}

fn preflight(root: &Dir, proposal: &Proposal) -> Result<Vec<CheckedTarget>, Error> {
    let mut plans = Vec::with_capacity(proposal.files.len());
    for file in &proposal.files {
        let allow_missing = proposal.create_parents && file.base_hash.is_none();
        let mut target = paths::inspect_target(root, &file.path, allow_missing).map_err(|error| {
            if file.base_hash.is_some()
                && matches!(&error, Error::Io { source, .. } if source.kind() == io::ErrorKind::NotFound)
            {
                stale(&file.path)
            } else {
                error
            }
        })?;
        if target
            .existing_parents
            .iter()
            .map(|step| step.opened.identity)
            .ne(file.parent_identities.iter().copied())
        {
            return Err(stale(&file.path));
        }
        match &mut target.leaf_state {
            LeafState::Missing if file.base_identity.is_none() => {}
            LeafState::Regular {
                file: opened,
                identity,
                ..
            } if Some(*identity) == file.base_identity => {
                verify_bytes(opened, file)?;
            }
            _ => return Err(stale(&file.path)),
        }
        plans.push(target);
    }
    Ok(plans)
}

fn verify_bytes(opened: &mut File, file: &Snapshot) -> Result<(), Error> {
    let mut bytes = Vec::new();
    opened
        .read_to_end(&mut bytes)
        .map_err(|error| Error::io(&file.path, error))?;
    if Some(hash(&bytes)) != file.base_hash {
        return Err(stale(&file.path));
    }
    Ok(())
}

fn verify_leaf(parent: &Dir, leaf: &OsStr, file: &Snapshot) -> Result<(), Error> {
    match paths::inspect_leaf_state(parent, leaf, &file.path)? {
        LeafState::Missing if file.base_identity.is_none() => Ok(()),
        LeafState::Regular {
            file: mut opened,
            identity,
            ..
        } if Some(identity) == file.base_identity => verify_bytes(&mut opened, file),
        _ => Err(stale(&file.path)),
    }
}

struct HeldLeaf {
    name: OsString,
    relative: PathBuf,
    opened: File,
    stat: EntryStat,
}

fn held_error(file: &Snapshot, relative: &Path) -> Error {
    Error::StaleHeld {
        path: file.path.clone(),
        held_at: relative.to_path_buf(),
    }
}

fn verified_open(parent: &Dir, leaf: &OsStr, file: &Snapshot) -> Result<File, Error> {
    let mut opened = fs_no_replace::open_held_file(parent, leaf).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            stale(&file.path)
        } else {
            Error::io(&file.path, error)
        }
    })?;
    let metadata = opened
        .metadata()
        .map_err(|error| Error::io(&file.path, error))?;
    if !metadata.is_file() || vw_platform::link_entry::is_link(&metadata) {
        return Err(stale(&file.path));
    }
    let (observed, _) = identity(&opened).map_err(|error| Error::io(&file.path, error))?;
    if Some(observed) != file.base_identity {
        return Err(stale(&file.path));
    }
    verify_bytes(&mut opened, file)?;
    let stat = fs_no_replace::stat_handle(&opened).map_err(|error| Error::io(&file.path, error))?;
    fs_no_replace::verify_entry_matches(parent, Some(&opened), &stat, leaf)
        .map_err(|_| stale(&file.path))?;
    Ok(opened)
}

fn held_name() -> Result<OsString, Error> {
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random).map_err(|error| Error::Entropy(error.to_string()))?;
    Ok(OsString::from(format!(
        ".vw-proposal-{:032x}.hold",
        u128::from_be_bytes(random)
    )))
}

fn held_relative(path: &Path, name: &OsStr) -> PathBuf {
    path.parent().unwrap_or_else(|| Path::new("")).join(name)
}

fn held_name_matches(parent: &Dir, name: &OsStr, opened: &File) -> bool {
    matches!(
        (fs_no_replace::stat_entry(parent, name), fs_no_replace::stat_handle(opened)),
        (Ok(named), Ok(held)) if named == held
    )
}

fn move_to_hold(
    parent: &Dir,
    leaf: &OsStr,
    file: &Snapshot,
    mut opened: File,
) -> Result<HeldLeaf, Error> {
    let before =
        fs_no_replace::stat_handle(&opened).map_err(|error| Error::io(&file.path, error))?;
    for _ in 0..8 {
        let name = held_name()?;
        let relative = held_relative(&file.path, &name);
        match fs_no_replace::place_verified(parent, Some(&opened), &before, leaf, &name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) if held_name_matches(parent, &name, &opened) => {
                return Err(held_error(file, &relative));
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidData | io::ErrorKind::NotFound
                ) =>
            {
                return Err(stale(&file.path));
            }
            Err(error) => return Err(Error::io(&file.path, error)),
        }
        let stat = fs_no_replace::stat_handle(&opened).map_err(|_| held_error(file, &relative))?;
        fs_no_replace::verify_entry_matches(parent, Some(&opened), &stat, &name)
            .map_err(|_| held_error(file, &relative))?;
        opened
            .seek(SeekFrom::Start(0))
            .map_err(|_| held_error(file, &relative))?;
        verify_bytes(&mut opened, file).map_err(|_| held_error(file, &relative))?;
        return Ok(HeldLeaf {
            name,
            relative,
            opened,
            stat,
        });
    }
    Err(Error::io(&file.path, io::ErrorKind::AlreadyExists.into()))
}

fn original_name_is_missing(
    parent: &Dir,
    leaf: &OsStr,
    file: &Snapshot,
    held: &HeldLeaf,
) -> Result<(), Error> {
    match paths::inspect_leaf_state(parent, leaf, &file.path) {
        Ok(LeafState::Missing) => Ok(()),
        _ => Err(held_error(file, &held.relative)),
    }
}

fn discard_hold(parent: &Dir, file: &Snapshot, held: &HeldLeaf) -> Result<(), Error> {
    fs_no_replace::unlink_verified(parent, Some(&held.opened), &held.stat, &held.name).map_err(
        |error| {
            if held_name_matches(parent, &held.name, &held.opened) {
                held_error(file, &held.relative)
            } else {
                Error::io(&file.path, error)
            }
        },
    )
}

#[cfg(test)]
thread_local! {
    static AFTER_LEAF_VERIFY: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn after_leaf_verified() {
    AFTER_LEAF_VERIFY.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });
}

#[cfg(not(test))]
fn after_leaf_verified() {}

#[cfg(test)]
thread_local! {
    static AFTER_HOLD: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn after_hold() {
    AFTER_HOLD.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });
}

#[cfg(not(test))]
fn after_hold() {}

fn new_parent(
    parent: &InspectedDir,
    name: &OsStr,
    path: &Path,
    created: &mut Vec<(FileIdentity, InspectedDir)>,
) -> Result<InspectedDir, Error> {
    match create_directory(&parent.dir, name, path) {
        Ok(opened) => {
            let held = opened
                .dir
                .try_clone()
                .map_err(|error| Error::io(path, error))?;
            created.push((
                parent.identity,
                InspectedDir {
                    dir: held,
                    identity: opened.identity,
                },
            ));
            Ok(opened)
        }
        Err(Error::Io { source, .. }) if source.kind() == io::ErrorKind::AlreadyExists => {
            let opened = paths::open_child_dir_nofollow(&parent.dir, name, path)?;
            if created
                .iter()
                .any(|(id, child)| *id == parent.identity && child.identity == opened.identity)
            {
                Ok(opened)
            } else {
                Err(stale(path))
            }
        }
        Err(error) => Err(error),
    }
}

fn create_directory(parent: &Dir, name: &OsStr, path: &Path) -> Result<InspectedDir, Error> {
    #[cfg(windows)]
    {
        let dir = vw_platform::proposal_mutation::create_directory(parent, name)
            .map_err(|error| Error::io(path, error))?;
        paths::inspected_dir(dir, path)
    }
    #[cfg(not(windows))]
    {
        parent
            .create_dir(name)
            .map_err(|error| Error::io(path, error))?;
        paths::open_child_dir_nofollow(parent, name, path)
    }
}

fn write(context: &mut ApplyContext, file: &Snapshot, plan: &CheckedTarget) -> Result<(), Error> {
    let root = &context.root;
    root.verify(&file.path)?;
    let checked = paths::verify_parents(root.opened(), &plan.existing_parents, &file.path)?;
    let mut added: Vec<CheckedStep> = Vec::with_capacity(plan.missing_parents.len());
    for name in &plan.missing_parents {
        let parent = added.last().map_or(checked, |step| &step.opened);
        added.push(CheckedStep {
            name: name.clone(),
            opened: new_parent(parent, name, &file.path, &mut context.created)?,
        });
    }
    let dir = &added.last().map_or(checked, |step| &step.opened).dir;
    let Some(new_bytes) = &file.content else {
        return remove(dir, &plan.leaf, file);
    };
    let mut temporary = Temporary::create(dir, &file.path)?;
    temporary
        .file
        .write_all(new_bytes)
        .map_err(|error| Error::io(&file.path, error))?;
    if let Some(permissions) = &file.permissions {
        temporary
            .file
            .set_permissions(permissions.clone())
            .map_err(|error| Error::io(&file.path, error))?;
    }

    root.verify(&file.path)?;
    let checked = paths::verify_parents(root.opened(), &plan.existing_parents, &file.path)?;
    paths::verify_parents(checked, &added, &file.path)?;
    if file.base_identity.is_none() {
        verify_leaf(dir, &plan.leaf, file)?;
        return temporary
            .publish(&plan.leaf)
            .map_err(|error| Error::io(&file.path, error));
    }
    let opened = verified_open(dir, &plan.leaf, file)?;
    after_leaf_verified();
    let held = move_to_hold(dir, &plan.leaf, file, opened)?;
    after_hold();
    original_name_is_missing(dir, &plan.leaf, file, &held)?;
    temporary
        .publish(&plan.leaf)
        .map_err(|_| held_error(file, &held.relative))?;
    discard_hold(dir, file, &held)
}

fn remove(parent: &Dir, leaf: &OsStr, file: &Snapshot) -> Result<(), Error> {
    let opened = verified_open(parent, leaf, file)?;
    after_leaf_verified();
    let held = move_to_hold(parent, leaf, file, opened)?;
    after_hold();
    original_name_is_missing(parent, leaf, file, &held)?;
    discard_hold(parent, file, &held)
}

struct Temporary<'a> {
    dir: &'a Dir,
    name: OsString,
    #[cfg(not(windows))]
    identity: FileIdentity,
    file: File,
    renamed: bool,
}

impl<'a> Temporary<'a> {
    fn create(dir: &'a Dir, path: &Path) -> Result<Self, Error> {
        for _ in 0..8 {
            let mut random = [0_u8; 8];
            getrandom::fill(&mut random).map_err(|error| Error::Entropy(error.to_string()))?;
            let name = OsString::from(format!(
                ".vw-proposal-{:016x}.tmp",
                u64::from_be_bytes(random)
            ));
            match create_temporary(dir, &name) {
                Ok(file) => {
                    return Ok(Self {
                        dir,
                        name,
                        #[cfg(not(windows))]
                        identity: identity(&file).map_err(|error| Error::io(path, error))?.0,
                        file,
                        renamed: false,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(Error::io(path, error)),
            }
        }
        Err(Error::io(path, io::ErrorKind::AlreadyExists.into()))
    }

    fn publish(&mut self, leaf: &OsStr) -> io::Result<()> {
        let expected = fs_no_replace::stat_handle(&self.file)?;
        fs_no_replace::place_verified(self.dir, Some(&self.file), &expected, &self.name, leaf)?;
        self.renamed = true;
        Ok(())
    }

    #[cfg(not(windows))]
    fn matches_name(&self) -> bool {
        matches!(
            paths::inspect_leaf_state(self.dir, &self.name, Path::new(&self.name)),
            Ok(LeafState::Regular { identity, .. }) if identity == self.identity
        )
    }
}

impl Drop for Temporary<'_> {
    fn drop(&mut self) {
        if self.renamed {
            return;
        }
        #[cfg(windows)]
        {
            let _ = vw_platform::proposal_mutation::delete_file(&self.file);
        }
        #[cfg(not(windows))]
        if self.matches_name() {
            let _ = self.dir.remove_file(&self.name);
        }
    }
}

#[cfg(windows)]
fn create_temporary(dir: &Dir, name: &OsStr) -> io::Result<File> {
    vw_platform::proposal_mutation::create_file(dir, name)
}

#[cfg(not(windows))]
fn create_temporary(dir: &Dir, name: &OsStr) -> io::Result<File> {
    use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt as _};
    use cap_std::fs::{OpenOptions, OpenOptionsExt as _};

    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create_new(true)
        .follow(FollowSymlinks::No);
    options.mode(0o600);
    dir.open_with(name, &options)
        .map(cap_std::fs::File::into_std)
}

#[cfg(test)]
#[path = "apply_tests.rs"]
mod tests;
