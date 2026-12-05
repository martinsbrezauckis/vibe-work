//! Pre-mutation Revert checks: alias/case/hardlink detection, kept-row guards, and folder-case refusals.
//!
//! Depends on: `baseline`, `files`, `model`, `paths`. Called by: `review`.

use crate::baseline::Baseline;
use crate::error::ChangesError;
use crate::files;
use crate::model::{ContentKind, Diff, FileChange, FileStatus};

/// A deletion must not name the same file as another baseline path, even if a case-only
/// rename with edits appeared as separate added and deleted rows. A restore must not write over a file
/// whose name differs from its own only in case.
pub(super) fn refuse_aliases(
    baseline: &Baseline,
    root: &files::CheckedRoot,
    fresh: &Diff,
    chosen: &[&FileChange],
    insensitive: bool,
) -> Result<(), ChangesError> {
    let entries = baseline.entries();
    let parent = |p: &[u8]| p.iter().rposition(|b| *b == b'/');
    let folders: std::collections::HashSet<&[u8]> = chosen
        .iter()
        .filter(|f| deleted_by_revert(f).is_some())
        .map(|f| &f.raw_path[..parent(&f.raw_path).unwrap_or(0)])
        .collect();
    let mut originals: Vec<&[u8]> = fresh
        .files
        .iter()
        .filter(|f| f.base_id.is_some())
        .map(|f| f.raw_old_path.as_deref().unwrap_or(&f.raw_path))
        .collect();
    originals.extend(
        entries
            .keys()
            .filter(|p| folders.contains(&p[..parent(p).unwrap_or(0)]))
            .map(Vec::as_slice),
    );
    let folded: std::collections::HashSet<String> = if insensitive {
        originals
            .iter()
            .map(|p| String::from_utf8_lossy(p).to_lowercase())
            .collect()
    } else {
        std::collections::HashSet::new()
    };
    // Refuse the action if this check finds that a deletion candidate shares its identity with another
    // baseline path. A folder may compare without case regardless of the root's case rules.
    let mut same_as: std::collections::HashMap<(u64, u64), Vec<&[u8]>> =
        std::collections::HashMap::new();
    for old in &originals {
        if let Some(identity) = files::identity_key(root, old)? {
            same_as.entry(identity).or_default().push(old);
        }
    }
    let refuse = || {
        Err(ChangesError::Refused(
            "Revert could not tell whether these paths refer to the same file. The files were kept. Check their names and try again.".into(),
        ))
    };
    for file in chosen.iter().filter(|f| deleted_by_revert(f).is_some()) {
        let ambiguous_case =
            insensitive && folded.contains(&String::from_utf8_lossy(&file.raw_path).to_lowercase());
        let hard_link = files::identity_key(root, &file.raw_path)?.is_some_and(|identity| {
            same_as
                .get(&identity)
                .is_some_and(|others| others.iter().any(|old| *old != file.raw_path.as_slice()))
        });
        if ambiguous_case || hard_link {
            return refuse();
        }
    }
    // A restore that creates a file needs the exact name to be free on any root: the file system itself says
    // what "the same name" is (case, Unicode form, a casefold folder). The listing only backs it up.
    let mut case_twins = files::CaseTwinCache::default();
    for file in chosen.iter().filter(|f| writes_a_missing_file(f)) {
        let target = file.raw_old_path.as_deref().unwrap_or(&file.raw_path);
        if !files::leaf_absent(root, target)?
            || (insensitive && case_twins.has_case_twin(root, target)?)
        {
            return refuse();
        }
    }
    Ok(())
}

/// A restore that creates a file the working tree does not have (a deleted file, or the old name of a
/// rename): anything standing under that name, in any case, is another file.
pub(super) fn writes_a_missing_file(file: &FileChange) -> bool {
    !file.case_only
        && file.content != ContentKind::LargeUntracked
        && file.base_id.is_some()
        && file.base_mode.is_some()
        && matches!(file.status, FileStatus::Deleted | FileStatus::Renamed)
}

pub(super) fn refuse_kept(file: &FileChange) -> Result<(), ChangesError> {
    if file.ignored_now == Some(true) {
        Err(ChangesError::Refused(
            "Revert keeps this file because git ignores it.".into(),
        ))
    } else if file.tracked_now == Some(true) {
        Err(ChangesError::Refused(
            "Revert keeps this file because git tracks it.".into(),
        ))
    } else if file.kept_on_revert {
        Err(ChangesError::Refused(
            "Revert keeps this file: it may have been here before the chat.".into(),
        ))
    } else {
        Ok(())
    }
}

/// The path a revert deletes: an added file, or the new path of a rename (not of a case-only rename on a
/// case-insensitive file system: that is renamed back).
pub(super) fn deleted_by_revert(file: &FileChange) -> Option<&str> {
    match file.status {
        FileStatus::Added => Some(file.path.as_str()),
        FileStatus::Renamed if !file.case_only => Some(file.path.as_str()),
        _ => None,
    }
}

/// Refuses to revert a case-only rename of a folder (`Docs/a.txt` -> `docs/a.txt`): renaming the file back
/// cannot change its folder's name, and renaming the folder would touch every file in it.
pub(super) fn refuse_folder_case(file: &FileChange) -> Result<(), ChangesError> {
    let parent = |p: &[u8]| p.iter().rposition(|b| *b == b'/').map(|i| p[..i].to_vec());
    match &file.raw_old_path {
        Some(old) if file.case_only && parent(old) != parent(&file.raw_path) => {
            Err(ChangesError::Refused(format!(
                "{} -> {}: a folder's name changed only in case; rename the folder back in your file manager (the Changes tab never renames folders)",
                crate::paths::display(old),
                file.path
            )))
        }
        _ => Ok(()),
    }
}
