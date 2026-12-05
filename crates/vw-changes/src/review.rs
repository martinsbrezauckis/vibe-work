//! Keep and revert: per hunk, per file, all. Keep moves the baseline (the user accepts the change); revert
//! changes the working tree back to the baseline (the user rejects it).
//!
//! Depends on: `baseline`, `diff`, `objects`, `linediff`, `files`, `model`, `error`. Called by: vw-core-api.
//! Invariants:
//! - Every action first refreshes and checks that the target is exactly what the user saw (file blob id,
//!   hunk id, or the whole diff's fingerprint). Anything else is `Stale` and nothing is written.
//! - Git never touches the working tree: a hunk is spliced in Rust from the two
//!   blobs the diff was made of, and files are written or deleted by `files`. Keep writes only our baseline
//!   index and objects (`hash-object --no-filters`, `update-index --index-info`).
//! - A revert deletes a file only when the request names it in `delete_paths`; for "all" the named set must
//!   equal the set it would delete. A folder is never deleted.
//! - An editor save is placed in the repository by comparing the file's path and the repository root in one
//!   canonical form (the same folder can be written several ways); a file outside the repository or the
//!   review's scope is never recorded.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use similar::{Algorithm, DiffTag};

use crate::baseline::Baseline;
use crate::diff::{compute, refresh};
use crate::error::ChangesError;
use crate::files;
use crate::linediff::{splice, split_lines};
use crate::model::{ContentKind, Diff, FileChange, FileStatus, Hunk, Target};
use crate::objects::{
    Entry, MAX_RESTORE_BLOB_BYTES, hash_bytes, read_blobs, read_blobs_bounded, update_index,
};

#[path = "revert_confirmation.rs"]
mod confirmation;
pub(crate) use confirmation::MAX_LARGE_REVERT_BYTES;
pub use confirmation::{RevertConfirmation, prepare_revert};

/// Attributes an editor save to the user by moving only its edits into the review baseline.
/// When a user edit overlaps an agent edit, the saved file becomes the baseline: this protects
/// the user's bytes from a later whole-file revert, at the cost of hiding that file's agent edits.
/// The caller holds the session tracker lock across the disk write and this operation.
///
/// `path` may name the file in any spelling of its folder: it is placed in the repository by comparing
/// canonical forms (see [`repository_relative`]). A file outside the repository or outside the review's
/// scope is not recorded (`Ok(None)`).
///
/// # Errors
/// Object or baseline persistence failures; the caller must leave the disk file untouched.
pub fn record_user_save(
    baseline: &mut Baseline,
    path: &Path,
    before: &[u8],
    after: &[u8],
) -> Result<Option<UserSaveUndo>, ChangesError> {
    if before == after {
        return Ok(None);
    }
    let repo = baseline.repo();
    let Some(relative) = repository_relative(&repo.root, path) else {
        return Ok(None);
    };
    let raw = crate::paths::os_bytes(relative.as_os_str());
    if !repo.scope.is_empty() && !raw.starts_with(format!("{}/", repo.scope).as_bytes()) {
        return Ok(None);
    }
    let entries = baseline.entries();
    let base = entries.get(&raw);
    if base.is_none() {
        // A picked or ignored file must not become part of review just because the editor saved it.
        let (fresh, _) = compute(baseline, false)?;
        if !fresh.files.iter().any(|file| file.raw_path == raw) {
            return Ok(None);
        }
    }
    let old = if let Some(entry) = base {
        let blobs = read_blobs(repo, &baseline.dir().current_index(), &[entry.id.as_str()])?;
        blobs
            .get(&entry.id)
            .cloned()
            .ok_or_else(|| ChangesError::BaselineLost(format!("blob {} is missing", entry.id)))?
    } else {
        Vec::new()
    };
    let attributed = merge_user_save(&old, before, after).unwrap_or_else(|| after.to_vec());
    let mode = base.map_or_else(|| "100644".to_owned(), |entry| entry.mode.clone());
    let id = hash_bytes(repo, &baseline.dir().base_index(), &attributed)?;
    let undo = UserSaveUndo {
        path: raw.clone(),
        previous: base.cloned(),
    };
    let recorded = update_index(
        repo,
        &baseline.dir().base_index(),
        &[],
        &[(raw, Entry { mode, id })],
    )
    .and_then(|()| baseline.commit_index());
    if let Err(error) = recorded {
        // `commit_index` can fail after updating both the index and the in-memory baseline.
        // Restore the previous entry before returning the failed save to the caller.
        if let Err(rollback) = undo_user_save(baseline, undo) {
            return Err(ChangesError::BaselineLost(format!(
                "the user save could not be recorded ({error}); baseline rollback failed ({rollback})"
            )));
        }
        return Err(error);
    }
    Ok(Some(undo))
}

/// The previous baseline entry of one editor save, for rollback if the disk replacement fails.
#[derive(Debug)]
pub struct UserSaveUndo {
    path: Vec<u8>,
    previous: Option<Entry>,
}

/// Restores the baseline after the editor's disk replacement failed.
///
/// # Errors
/// Git object or baseline persistence failures.
pub fn undo_user_save(baseline: &mut Baseline, undo: UserSaveUndo) -> Result<(), ChangesError> {
    let (removals, upserts) = match undo.previous {
        Some(entry) => (Vec::new(), vec![(undo.path, entry)]),
        None => (vec![undo.path], Vec::new()),
    };
    update_index(
        baseline.repo(),
        &baseline.dir().base_index(),
        &removals,
        &upserts,
    )?;
    baseline.commit_index()
}

/// `path` relative to the working tree `root`, or `None` when the file lies outside it.
///
/// The two paths are compared in one canonical form because the same folder can be written several ways: git
/// answers the root with symlinks resolved (`/private/var/...` for a macOS `/var/...` folder, the real folder
/// for one reached through a link) and on Windows as `C:/...`, while the caller may hold the verbatim
/// `\\?\C:\...` form, a short name such as `RUNNER~1`, another drive-letter case or other separators. Both sides
/// go through `std::fs::canonicalize`, which answers one form for both (on Windows always the verbatim form, so a
/// long file path and a short root can never end up in different spellings). Only the file's folder is
/// canonicalized and the file name joined back: the file may be new, and a file that is itself a symlink is
/// the link, never its target. When either side cannot be canonicalized (it is gone), the paths are compared
/// as written. Also used by the editor's saved-version comparison (vw-core-api `files_saved`).
#[must_use]
pub fn repository_relative(root: &Path, path: &Path) -> Option<PathBuf> {
    let file = path
        .file_name()
        .zip(path.parent())
        .and_then(|(name, folder)| folder.canonicalize().ok().map(|folder| folder.join(name)));
    match root.canonicalize().ok().zip(file) {
        Some((root, file)) => file.strip_prefix(&root).ok().map(Path::to_path_buf),
        None => path.strip_prefix(root).ok().map(Path::to_path_buf),
    }
}

/// Replay user changes from `before` to `after` onto the pre-agent baseline. Return None when
/// their line ranges overlap agent changes or the bounded diff cannot map them unambiguously.
fn merge_user_save(base: &[u8], before: &[u8], after: &[u8]) -> Option<Vec<u8>> {
    let merged = replay_edits(base, before, after)?;
    // A repeated-line match may place a user edit at the wrong identical block. Require that
    // replaying the agent's changes onto the candidate recovers the exact saved bytes.
    (replay_edits(&merged, base, before).as_deref() == Some(after)).then_some(merged)
}

fn replay_edits(base: &[u8], before: &[u8], after: &[u8]) -> Option<Vec<u8>> {
    let (base, before, after) = (split_lines(base), split_lines(before), split_lines(after));
    let deadline = Instant::now() + Duration::from_millis(250);
    let agent =
        similar::capture_diff_slices_deadline(Algorithm::Myers, &base, &before, Some(deadline));
    let user =
        similar::capture_diff_slices_deadline(Algorithm::Myers, &before, &after, Some(deadline));
    let mut mapped = vec![None; before.len()];
    for op in agent {
        if op.tag() == DiffTag::Equal {
            for (b, a) in op.old_range().zip(op.new_range()) {
                mapped[a] = Some(b);
            }
        }
    }
    let mut edits = Vec::new();
    for op in user {
        if op.tag() == DiffTag::Equal {
            continue;
        }
        let a = op.old_range();
        let b = op.new_range();
        let at = if a.is_empty() {
            match (
                a.start.checked_sub(1).and_then(|i| mapped[i]),
                mapped.get(a.start).copied().flatten(),
            ) {
                (Some(left), Some(right)) if left + 1 == right => right,
                (None, Some(right)) if a.start == 0 => right,
                (Some(left), None) if a.start == before.len() => left + 1,
                (None, None) if base.is_empty() && before.is_empty() => 0,
                _ => return None,
            }
        } else {
            let first = mapped[a.start]?;
            if !a
                .clone()
                .enumerate()
                .all(|(offset, i)| mapped[i] == Some(first + offset))
            {
                return None;
            }
            first
        };
        edits.push((at, a.len(), b));
    }
    let mut out = base;
    for (at, len, replacement) in edits.into_iter().rev() {
        out.splice(at..at + len, after[replacement].iter().copied());
    }
    Some(out.into_iter().flatten().copied().collect())
}

/// Accepts the target: the baseline moves so it no longer shows as a change. Returns the fresh diff.
///
/// # Errors
/// `Stale`, `Refused` (a hunk of a non-text file), git failures.
pub fn keep(baseline: &mut Baseline, target: &Target) -> Result<Diff, ChangesError> {
    baseline.verify_checkout()?;
    let _root = files::CheckedRoot::open(&baseline.repo().root, baseline.root_identity())?;
    // Every action reads and hashes every file again: it never relies on the stat cache.
    let (fresh, _current) = compute(baseline, false)?;
    let repo = baseline.repo().clone();
    let base_index = baseline.dir().base_index();
    match target {
        Target::All { fingerprint } => {
            if *fingerprint != fresh.fingerprint {
                return Err(ChangesError::Stale { path: "*".into() });
            }
            // Review integrity: "keep all" accepts only what the user was shown line by line. Files too
            // large to show, binary files, large untracked files and submodules stay un-kept until they are
            // kept one by one.
            let mut removals = Vec::new();
            let mut upserts = Vec::new();
            for file in fresh.files.iter().filter(|f| shown_in_full(f)) {
                base_update(file, &mut removals, &mut upserts);
            }
            update_index(&repo, &base_index, &removals, &upserts)?;
        }
        Target::File { path, blob } => {
            let file = checked_file(&fresh, path, blob.as_deref())?;
            if file.content == ContentKind::LargeUntracked {
                let mut large = baseline.large().to_vec();
                large.push(crate::worktree::LargeFile {
                    path: file.path.clone(),
                    size: file.size.unwrap_or(0),
                    modified_ms: modified_ms(baseline, &file.raw_path),
                    raw: file.raw_path.clone(),
                    id: crate::paths::inside_bytes(&baseline.repo().root, &file.raw_path)
                        .ok()
                        .and_then(|full| crate::origin::probe(&full))
                        .map(|p| p.id),
                });
                baseline.set_large(large);
            } else {
                let mut removals = Vec::new();
                let mut upserts = Vec::new();
                base_update(file, &mut removals, &mut upserts);
                update_index(&repo, &base_index, &removals, &upserts)?;
            }
        }
        Target::Hunk {
            path,
            blob,
            hunk_id,
        } => {
            let file = checked_file(&fresh, path, blob.as_deref())?;
            let hunk = hunk_of(file, hunk_id)?;
            let (base_bytes, work_bytes) = both_sides(baseline, file)?;
            let (old, new) = (split_lines(&base_bytes), split_lines(&work_bytes));
            let (old_at, new_at) = (hunk.old_at as usize, hunk.new_at as usize);
            let moved = splice(
                &old,
                old_at,
                hunk.old_lines as usize,
                &new[new_at..new_at + hunk.new_lines as usize],
            );
            let id = hash_bytes(&repo, &base_index, &moved)?;
            let base_path = file
                .raw_old_path
                .clone()
                .unwrap_or_else(|| file.raw_path.clone());
            let mode = file.base_mode.clone().unwrap_or_else(|| "100644".into());
            update_index(&repo, &base_index, &[], &[(base_path, Entry { mode, id })])?;
        }
    }
    baseline.commit_index()?;
    refresh(baseline)
}

/// Rejects the target: the working tree goes back to the baseline for it. Returns the fresh diff.
///
/// # Errors
/// `Stale`, `Refused`, `ConfirmDeletes` (the request did not name every file it would delete), git and
/// filesystem failures.
pub fn revert(
    baseline: &Baseline,
    target: &Target,
    delete_paths: &[String],
) -> Result<Diff, ChangesError> {
    revert_with_case(
        baseline,
        target,
        delete_paths,
        crate::worktree::case_insensitive_or_unknown(&baseline.repo().root),
    )
}

fn revert_with_case(
    baseline: &Baseline,
    target: &Target,
    delete_paths: &[String],
    insensitive: bool,
) -> Result<Diff, ChangesError> {
    revert_inner(baseline, target, delete_paths, insensitive, None, || {})
}

/// Applies the exact deletions from a confirmation. Consumes the confirmation even on failure.
///
/// # Errors
/// Returns stale for mismatched confirmation, target or bytes, or the usual Revert errors.
pub fn revert_confirmed(
    baseline: &Baseline,
    target: &Target,
    delete_paths: &[String],
    prepared: RevertConfirmation,
) -> Result<Diff, ChangesError> {
    let result = revert_inner(
        baseline,
        target,
        delete_paths,
        crate::worktree::case_insensitive_or_unknown(&baseline.repo().root),
        Some(&prepared),
        || {},
    );
    drop(prepared);
    result
}

#[cfg(test)]
fn revert_hooked(
    baseline: &Baseline,
    target: &Target,
    delete_paths: &[String],
    insensitive: bool,
    after_compute: impl FnOnce(),
) -> Result<Diff, ChangesError> {
    revert_inner(
        baseline,
        target,
        delete_paths,
        insensitive,
        None,
        after_compute,
    )
}

fn revert_inner(
    baseline: &Baseline,
    target: &Target,
    delete_paths: &[String],
    insensitive: bool,
    prepared: Option<&RevertConfirmation>,
    after_compute: impl FnOnce(),
) -> Result<Diff, ChangesError> {
    if let Some(prepared) = prepared {
        prepared.check(baseline, target, delete_paths)?;
    }
    baseline.verify_checkout()?;
    let hold_conflicts = crate::hold_recovery::recover_for_baseline(baseline);
    let root = files::CheckedRoot::open(&baseline.repo().root, baseline.root_identity())?;
    let started = std::time::SystemTime::now();
    // A Revert refreshes without the stat cache and uses the prepared digest for each large deletion.
    let (mut fresh, _) = compute(baseline, false)?;
    let named: BTreeSet<&str> = delete_paths.iter().map(String::as_str).collect();
    confirmation::bind_large_digests(&mut fresh.files, target, &named, prepared)?;
    after_compute();
    // compute() looked at the checkout by its path: the folder must still be the one opened above.
    root.verify(baseline.root_identity())?;
    baseline.verify_checkout()?;
    let kept = |file: &FileChange| prepared.is_some_and(|plan| plan.keeps(file));
    match target {
        Target::All { fingerprint } => {
            if *fingerprint != fresh.fingerprint {
                return Err(ChangesError::Stale { path: "*".into() });
            }
            let chosen: Vec<&FileChange> = fresh
                .files
                .iter()
                .filter(|f| f.content != ContentKind::Submodule && !f.kept_on_revert && !kept(f))
                .collect();
            let deletes: BTreeSet<&str> =
                chosen.iter().filter_map(|f| deleted_by_revert(f)).collect();
            if deletes != named {
                if prepared.is_some() {
                    return Err(ChangesError::Stale { path: "*".into() });
                }
                return Err(ChangesError::ConfirmDeletes {
                    paths: deletes.iter().map(|p| (*p).to_owned()).collect(),
                });
            }
            apply_files(
                baseline,
                &root,
                &fresh,
                &chosen,
                started,
                insensitive,
                &hold_conflicts,
            )?;
        }
        Target::File { path, blob } => {
            let file = checked_file(&fresh, path, blob.as_deref())?;
            crate::hold_recovery::refuse_conflict(&hold_conflicts, file)?;
            if kept(file) {
                return refresh(baseline);
            }
            refuse_kept(file)?;
            if file.content == ContentKind::Submodule {
                return Err(ChangesError::Refused(
                    "a submodule is reviewed in its own repository".into(),
                ));
            }
            if let Some(gone) = deleted_by_revert(file)
                && !named.contains(gone)
            {
                return Err(ChangesError::ConfirmDeletes {
                    paths: vec![gone.to_owned()],
                });
            }
            apply_files(
                baseline,
                &root,
                &fresh,
                &[file],
                started,
                insensitive,
                &hold_conflicts,
            )?;
        }
        Target::Hunk {
            path,
            blob,
            hunk_id,
        } => {
            let file = checked_file(&fresh, path, blob.as_deref())?;
            crate::hold_recovery::refuse_conflict(&hold_conflicts, file)?;
            refuse_kept(file)?;
            revert_hunk(baseline, &root, file, hunk_id, started)?;
        }
    }
    refresh(baseline)
}

fn revert_hunk(
    baseline: &Baseline,
    root: &files::CheckedRoot,
    file: &FileChange,
    hunk_id: &str,
    started: std::time::SystemTime,
) -> Result<(), ChangesError> {
    let hunk = hunk_of(file, hunk_id)?;
    let (base_bytes, work_bytes) = both_sides(baseline, file)?;
    let (old, new) = (split_lines(&base_bytes), split_lines(&work_bytes));
    let (old_at, new_at) = (hunk.old_at as usize, hunk.new_at as usize);
    let back = splice(
        &new,
        new_at,
        hunk.new_lines as usize,
        &old[old_at..old_at + hunk.old_lines as usize],
    );
    let mode = file.mode.clone().unwrap_or_else(|| "100644".into());
    let watch = files::Watch::for_files(root, started, &[file])?;
    watch.check(root, &file.raw_path)?;
    verify_content(baseline, root, file)?;
    let expected = files::Expected::for_baseline(&watch, baseline, file);
    files::write_verified(root, &file.raw_path, &back, &mode, &expected)
}

#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_CASE_RENAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = std::cell::RefCell::new(None);
}

fn apply_files(
    baseline: &Baseline,
    root: &files::CheckedRoot,
    fresh: &Diff,
    chosen: &[&FileChange],
    started: std::time::SystemTime,
    insensitive: bool,
    hold_conflicts: &[crate::hold_recovery::ConflictNotice],
) -> Result<(), ChangesError> {
    // Refusals come before the first write: a revert never stops half done for them.
    refuse_aliases(baseline, root, fresh, chosen, insensitive)?;
    for file in chosen {
        crate::hold_recovery::refuse_conflict(hold_conflicts, file)?;
        refuse_folder_case(file)?;
    }
    #[cfg(not(unix))]
    files::check_links(baseline, root, chosen)?;
    let watch = files::Watch::for_files(root, started, chosen)?;
    for file in chosen
        .iter()
        .filter(|file| file.content == ContentKind::LargeUntracked)
    {
        watch.check(root, &file.raw_path)?;
        verify_content(baseline, root, file)?;
    }
    let mut changed = false;
    for file in chosen {
        restore(baseline, root, &watch, file, &mut changed)
            .map_err(|error| files::partial_error(error, changed))?;
    }
    for file in chosen.iter().filter(|f| deleted_by_revert(f).is_some()) {
        delete_reverted(baseline, root, &watch, file)
            .map_err(|error| files::partial_error(error, changed))?;
        changed = true;
    }
    Ok(())
}

/// Writes the baseline version of `file` back (nothing for a file the baseline does not have). A case-only
/// rename on a case-insensitive file system is first renamed back: there, writing the old name would write
/// the same file, and deleting the new name afterwards would delete the user's only copy.
fn restore(
    baseline: &Baseline,
    root: &files::CheckedRoot,
    watch: &files::Watch,
    file: &FileChange,
    changed: &mut bool,
) -> Result<(), ChangesError> {
    let mut renamed_back = false;
    if file.case_only
        && let Some(old) = &file.raw_old_path
    {
        verify_content(baseline, root, file)?;
        watch.check(root, &file.raw_path)?;
        watch.check(root, old)?;
        let expected = files::Expected::for_baseline(watch, baseline, file);
        files::rename_back_verified(root, &file.raw_path, old, &expected)?;
        *changed = true;
        #[cfg(test)]
        AFTER_CASE_RENAME.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        renamed_back = true;
    }
    let (Some(id), Some(mode)) = (&file.base_id, &file.base_mode) else {
        return Ok(());
    };
    if file.content == ContentKind::LargeUntracked
        || (renamed_back && file.base_id == file.blob && file.base_mode == file.mode)
    {
        return Ok(());
    }
    let blobs = read_blobs_bounded(
        baseline.repo(),
        &baseline.dir().current_index(),
        &[id.as_str()],
        MAX_RESTORE_BLOB_BYTES,
    )?;
    let bytes = blobs
        .get(id)
        .ok_or_else(|| ChangesError::BaselineLost(format!("blob {id} is missing")))?;
    let path = file.raw_old_path.as_deref().unwrap_or(&file.raw_path);
    let mut moved = None;
    if renamed_back {
        let mut copy = file.clone();
        copy.raw_path = path.to_vec();
        verify_content(baseline, root, &copy)?;
        watch.check(root, path)?;
        moved = Some(copy);
    } else {
        watch.check(root, path)?;
        if writes_a_missing_file(file) {
            // Created by this restore: the name must have been free when the action looked, and still be.
            if !watch.absent_at_start(path) || !files::leaf_absent(root, path)? {
                return Err(ChangesError::Stale {
                    path: file.path.clone(),
                });
            }
        } else {
            verify_content(baseline, root, file)?;
        }
    }
    if !renamed_back && writes_a_missing_file(file) {
        files::write_no_replace(root, path, bytes, mode)?;
    } else {
        let target_file = moved.as_ref().unwrap_or(file);
        let expected = files::Expected::for_baseline(watch, baseline, target_file);
        files::write_verified(root, path, bytes, mode, &expected)?;
    }
    *changed = true;
    Ok(())
}

fn delete_reverted(
    baseline: &Baseline,
    root: &files::CheckedRoot,
    watch: &files::Watch,
    file: &FileChange,
) -> Result<(), ChangesError> {
    watch.check(root, &file.raw_path)?;
    if file.content != ContentKind::LargeUntracked {
        verify_content(baseline, root, file)?;
    }
    crate::worktree::check_delete(baseline.repo(), &file.raw_path)?;
    let expected = files::Expected::for_baseline(watch, baseline, file);
    files::delete_verified(root, &file.raw_path, &expected, || {
        crate::worktree::check_delete(baseline.repo(), &file.raw_path)
    })
}

/// A text or binary file is still the very version the diff showed: it is read again in full through the
/// anchored parent just before a write or delete, whatever its length or modification time say. Too-large
/// rows with blob IDs and large untracked rows with a reviewed digest are streamed.
fn verify_content(
    baseline: &Baseline,
    root: &files::CheckedRoot,
    file: &FileChange,
) -> Result<(), ChangesError> {
    files::verify_content(root, &baseline.repo().object_format, file)
}

/// The baseline and current bytes of a text file (from the blobs the diff was made of).
fn both_sides(baseline: &Baseline, file: &FileChange) -> Result<(Vec<u8>, Vec<u8>), ChangesError> {
    let (Some(base), Some(work)) = (&file.base_id, &file.blob) else {
        return Err(ChangesError::Refused(format!(
            "{} has no separate hunks",
            file.path
        )));
    };
    let mut blobs = read_blobs(
        baseline.repo(),
        &baseline.dir().current_index(),
        &[base.as_str(), work.as_str()],
    )?;
    let base_bytes = blobs
        .remove(base)
        .ok_or_else(|| ChangesError::BaselineLost(format!("blob {base} is missing")))?;
    let work_bytes = if work == base {
        base_bytes.clone()
    } else {
        blobs.remove(work).ok_or_else(|| ChangesError::Stale {
            path: file.path.clone(),
        })?
    };
    Ok((base_bytes, work_bytes))
}

/// The file at `path` in `fresh`, if its blob is the one the user saw.
fn checked_file<'a>(
    fresh: &'a Diff,
    path: &str,
    blob: Option<&str>,
) -> Result<&'a FileChange, ChangesError> {
    let file = fresh.file(path).ok_or_else(|| ChangesError::Stale {
        path: path.to_owned(),
    })?;
    if file.blob.as_deref() != blob {
        return Err(ChangesError::Stale {
            path: path.to_owned(),
        });
    }
    Ok(file)
}

/// The hunk with `id`; hunk actions need a text file (not a symlink) that exists on both sides.
fn hunk_of<'a>(file: &'a FileChange, id: &str) -> Result<&'a Hunk, ChangesError> {
    let symlink =
        file.mode.as_deref() == Some("120000") || file.base_mode.as_deref() == Some("120000");
    if file.content != ContentKind::Text
        || symlink
        || !matches!(file.status, FileStatus::Modified | FileStatus::Renamed)
    {
        return Err(ChangesError::Refused(format!(
            "{} has no separate hunks: keep or revert the whole file",
            file.path
        )));
    }
    file.hunks
        .iter()
        .find(|h| h.id == id)
        .ok_or_else(|| ChangesError::Stale {
            path: file.path.clone(),
        })
}

#[cfg(test)]
#[path = "review_alias_tests.rs"]
mod alias_tests;

#[cfg(test)]
#[path = "review_case_tests.rs"]
mod case_tests;

#[cfg(test)]
#[path = "review_rename_tests.rs"]
mod rename_tests;

#[cfg(test)]
#[path = "strong_hash_tests.rs"]
mod strong_hash_tests;

#[cfg(test)]
#[path = "revert_followup_tests.rs"]
mod followup_tests;

#[path = "review_preflight.rs"]
mod preflight;
use preflight::{
    deleted_by_revert, refuse_aliases, refuse_folder_case, refuse_kept, writes_a_missing_file,
};

/// True when the user saw this file's change in full (a text diff with its hunks, or a mode-only change).
fn shown_in_full(file: &FileChange) -> bool {
    file.content == ContentKind::Text
}

/// The baseline index changes that accept `file` as it is now.
fn base_update(
    file: &FileChange,
    removals: &mut Vec<Vec<u8>>,
    upserts: &mut Vec<(Vec<u8>, Entry)>,
) {
    if let Some(old) = &file.raw_old_path {
        removals.push(old.clone());
    }
    match (&file.blob, &file.mode) {
        (Some(id), Some(mode)) => upserts.push((
            file.raw_path.clone(),
            Entry {
                mode: mode.clone(),
                id: id.clone(),
            },
        )),
        _ => removals.push(file.raw_path.clone()),
    }
}

fn modified_ms(baseline: &Baseline, path: &[u8]) -> u64 {
    crate::paths::inside_bytes(&baseline.repo().root, path)
        .ok()
        .and_then(|full| std::fs::symlink_metadata(full).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
