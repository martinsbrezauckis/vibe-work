//! The large-file digests captured when a Revert deletion confirmation is prepared.
//! Called by `review` and held by the core until the matching action is consumed.

use std::collections::{BTreeMap, BTreeSet};

use super::{checked_file, deleted_by_revert, refuse_kept};
use crate::baseline::Baseline;
use crate::error::ChangesError;
use crate::files::{self, CheckedRoot, Content};
use crate::model::{ContentKind, FileChange, Target};
use crate::objects::MAX_RESTORE_BLOB_BYTES;
use crate::store::{BaselineState, CheckoutIdentity};

pub(crate) const MAX_LARGE_REVERT_BYTES: u64 = MAX_RESTORE_BLOB_BYTES as u64;

/// The exact deletions and large-file digests offered by one Revert confirmation.
#[derive(Debug)]
pub struct RevertConfirmation {
    target: Target,
    baseline: BaselineState,
    checkout: CheckoutIdentity,
    deletes: BTreeSet<String>,
    digests: BTreeMap<Vec<u8>, Option<String>>,
    kept: BTreeMap<String, String>,
}

impl RevertConfirmation {
    /// Files this confirmation says will be deleted.
    #[must_use]
    pub fn delete_paths(&self) -> &BTreeSet<String> {
        &self.deletes
    }

    /// Files this confirmation leaves in place, with the reason to show for each.
    #[must_use]
    pub fn kept(&self) -> &BTreeMap<String, String> {
        &self.kept
    }

    pub(super) fn check(
        &self,
        baseline: &Baseline,
        target: &Target,
        delete_paths: &[String],
    ) -> Result<(), ChangesError> {
        if &self.baseline != baseline.state()
            || &self.checkout != baseline.opened_identity()
            || self.target != *target
            || self
                .deletes
                .iter()
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
                != delete_paths.iter().map(String::as_str).collect()
        {
            return Err(stale("*"));
        }
        Ok(())
    }

    pub(super) fn keeps(&self, file: &FileChange) -> bool {
        matches!(self.digests.get(&file.raw_path), Some(None))
    }
}

fn stale(path: &str) -> ChangesError {
    ChangesError::Stale { path: path.into() }
}

/// Prepares the confirmation without starting a Revert. Hashes only selected large untracked files.
///
/// # Errors
/// Returns stale for a changed review, or a checkout or filesystem error if the review cannot be read.
pub fn prepare_revert(
    baseline: &Baseline,
    target: &Target,
) -> Result<RevertConfirmation, ChangesError> {
    baseline.verify_checkout()?;
    let root_id = baseline.root_identity();
    let root = CheckedRoot::open(&baseline.repo().root, root_id)?;
    let (fresh, _) = crate::diff::compute_for_confirmation(baseline)?;
    let files: Vec<_> = match target {
        Target::All { fingerprint } if *fingerprint == fresh.fingerprint => fresh
            .files
            .iter()
            .filter(|file| file.content != ContentKind::Submodule && !file.kept_on_revert)
            .collect(),
        Target::File { path, blob } => {
            let file = checked_file(&fresh, path, blob.as_deref())?;
            refuse_kept(file)?;
            vec![file]
        }
        _ => return Err(stale("*")),
    };
    let mut prepared = RevertConfirmation {
        target: target.clone(),
        baseline: baseline.state().clone(),
        checkout: baseline.opened_identity().clone(),
        deletes: BTreeSet::new(),
        digests: BTreeMap::new(),
        kept: BTreeMap::new(),
    };
    for (file, path) in files
        .into_iter()
        .filter_map(|file| deleted_by_revert(file).map(|p| (file, p)))
    {
        if file.content == ContentKind::LargeUntracked {
            let measured = if file.size.is_some_and(|size| size > MAX_LARGE_REVERT_BYTES) {
                Content::TooLong
            } else {
                files::content_sha256(&root, &file.raw_path, MAX_LARGE_REVERT_BYTES)?
            };
            let digest = match measured {
                Content::Id(digest) => Some(digest),
                Content::TooLong => None,
                Content::Absent => return Err(stale(path)),
            };
            if digest.is_none() {
                prepared.kept.insert(path.to_owned(), format!(
                    "Revert kept {path} because it is too large to check. Delete it yourself if you no longer need it."
                ));
            }
            prepared.digests.insert(file.raw_path.clone(), digest);
        }
        if !prepared.keeps(file) {
            prepared.deletes.insert(path.to_owned());
        }
    }
    root.verify(root_id)?;
    baseline.verify_checkout()?;
    Ok(prepared)
}

pub(super) fn bind_large_digests(
    files: &mut [FileChange],
    target: &Target,
    deletes: &BTreeSet<&str>,
    prepared: Option<&RevertConfirmation>,
) -> Result<(), ChangesError> {
    for file in files
        .iter_mut()
        .filter(|file| file.content == ContentKind::LargeUntracked && !file.kept_on_revert)
    {
        let selected = match target {
            Target::All { .. } => true,
            Target::File { path, .. } => file.path == *path,
            Target::Hunk { .. } => false,
        };
        if selected && deletes.contains(file.path.as_str()) {
            let digest = prepared
                .and_then(|plan| plan.digests.get(&file.raw_path))
                .and_then(Option::as_ref)
                .ok_or_else(|| stale(&file.path))?;
            file.content_sha256 = Some(digest.clone());
        }
    }
    Ok(())
}
