//! Crash-recovery journal for Revert hold entries left behind when the app stops mid-operation.
//!
//! Records each `.vw-revert-hold-*` move and its file identity in `<changes_dir>/revert-holds/`,
//! uses identity-rechecked no-replace operations to restore them, and retains unresolved records with a path notice.
//! Final Unix name operations inherit the best-effort checks documented in `fs_no_replace`.
//! Recovery never removes a temporary entry (`.vw-revert-*.tmp`) of an interrupted Revert: it leaves it where
//! it is and logs it.
//! A record is removed only after verified completion, or when there is proof no hold needs recovery.
//! Both the scan and the normal operation keep the journal lock through that decision.
//!
//! Depends on: `files`, `paths`, `store`, `vw_platform::{atomic_file, fs_no_replace}`.
//! Called by: `files_mutate`, `baseline`, `diff`, `review`.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
#[cfg(not(test))]
use vw_platform::fs_no_replace::stat_handle;
use vw_platform::fs_no_replace::{
    EntryStat, open_held_file, place_verified, stat_entry, unlink_verified, verify_entry_matches,
};

use crate::error::ChangesError;
use crate::files::{CheckedRoot, parent};
#[cfg(test)]
use crate::hold_recovery_tests::stat_handle;
use crate::model::FileChange;
use crate::paths;
use crate::store::SessionDir;

const HOLD_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum HoldState {
    Active,
    KeptConflict,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HoldRecord {
    pub(crate) version: u32,
    pub(crate) id: String,
    pub(crate) repo_root: PathBuf,
    pub(crate) root_identity: (u64, u64),
    pub(crate) rel_path: Vec<u8>,
    pub(crate) hold_rel_path: Vec<u8>,
    pub(crate) hold_name: String,
    pub(crate) temp_name: Option<String>,
    pub(crate) temp_identity: Option<(u64, u64)>,
    pub(crate) expected_identity: Option<(u64, u64)>,
    pub(crate) held_identity: Option<(u64, u64)>,
    pub(crate) held_is_symlink: bool,
    pub(crate) held_len: Option<u64>,
    pub(crate) state: HoldState,
}

pub(crate) struct ConflictNotice {
    paths: Option<[Vec<u8>; 2]>,
    pub(crate) message: String,
}

pub(crate) struct JournalGuard {
    path: PathBuf,
    _lock: File,
}

impl JournalGuard {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin(
        dir: &SessionDir,
        repo_root: &Path,
        root_identity: (u64, u64),
        rel_path: &[u8],
        hold_name: &str,
        temp: Option<(&str, Option<(u64, u64)>)>,
        expected_identity: Option<(u64, u64)>,
        expected_is_symlink: bool,
        expected_len: Option<u64>,
    ) -> Result<Self, ChangesError> {
        let holds_dir = dir.holds_dir();
        std::fs::create_dir_all(&holds_dir)
            .map_err(|e| ChangesError::io("create", &holds_dir, e))?;
        let lock = lock_journal(&holds_dir)
            .map_err(|_| ChangesError::Refused(journal_read_notice(&holds_dir)))?;
        let id = format!(
            "{}-{}",
            hold_name.trim_start_matches('.').trim_end_matches(".tmp"),
            crate::store::now_ms()
        );
        let hold_rel_path = join_rel_sibling(rel_path, hold_name);
        let record = HoldRecord {
            version: HOLD_VERSION,
            id: id.clone(),
            repo_root: repo_root.to_path_buf(),
            root_identity,
            rel_path: rel_path.to_vec(),
            hold_rel_path,
            hold_name: hold_name.to_owned(),
            temp_name: temp.map(|(n, _)| n.to_owned()),
            temp_identity: temp.and_then(|(_, id)| id),
            expected_identity,
            held_identity: None,
            held_is_symlink: expected_is_symlink,
            held_len: expected_len,
            state: HoldState::Active,
        };
        let path = holds_dir.join(format!("{id}.json"));
        write_record(&path, &record)?;
        Ok(Self { path, _lock: lock })
    }

    /// The checked operation finished, or there was no move into the hold.
    pub(crate) fn finish(self) -> Result<(), ChangesError> {
        resolve_record(&self.path).map_err(ChangesError::Refused)
    }
}

/// Serializes recovery against a live normal-path journal, including before its hold move.
/// The lock has a stable name outside the record directory and is never unlinked.
fn lock_journal(holds_dir: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(holds_dir.with_extension("lock"))?;
    file.lock()?;
    Ok(file)
}

pub(crate) fn hold_rel_display(rel: &[u8], hold_name: &str) -> String {
    paths::display(&join_rel_sibling(rel, hold_name))
}

fn resolve_record(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(format!(
            "Revert could not remove recovery information at {}.",
            path.display()
        )),
    }
}

fn join_rel_sibling(rel: &[u8], sibling: &str) -> Vec<u8> {
    match rel.iter().rposition(|b| *b == b'/') {
        Some(at) => {
            let mut out = rel[..=at].to_vec();
            out.extend_from_slice(sibling.as_bytes());
            out
        }
        None => sibling.as_bytes().to_vec(),
    }
}

fn write_record(path: &Path, record: &HoldRecord) -> Result<(), ChangesError> {
    let bytes = serde_json::to_vec(record)
        .map_err(|e| ChangesError::Parse(format!("hold journal: {e}")))?;
    vw_platform::atomic_file::replace_file(
        path,
        &bytes,
        vw_platform::atomic_file::MetadataPolicy::NewFile,
    )
    .map_err(|e| ChangesError::io("write", path, e))
}

fn is_exact_hold_name(name: &str) -> bool {
    let Some(middle) = name
        .strip_prefix(".vw-revert-hold-")
        .and_then(|s| s.strip_suffix(".tmp"))
    else {
        return false;
    };
    is_pid_seq_pair(middle)
}

fn is_exact_temp_name(name: &str) -> bool {
    if name.starts_with(".vw-revert-hold-") {
        return false;
    }
    let Some(middle) = name
        .strip_prefix(".vw-revert-")
        .and_then(|s| s.strip_suffix(".tmp"))
    else {
        return false;
    };
    is_pid_seq_pair(middle)
}

fn is_pid_seq_pair(middle: &str) -> bool {
    let Some((pid, seq)) = middle.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && !seq.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && seq.bytes().all(|b| b.is_ascii_digit())
}

fn kept_notice(record: &HoldRecord) -> String {
    let orig = paths::display(&record.rel_path);
    let hold = paths::display(&record.hold_rel_path);
    format!(
        "{hold} holds a previous copy of {orig} from an interrupted Revert because {orig} already exists. Both were kept."
    )
}

fn journal_read_notice(path: &Path) -> String {
    format!(
        "Revert could not read its recovery information at {}. A previous copy of a file may still be kept in that folder.",
        path.display()
    )
}

pub(super) fn unverified_notice(rel: &[u8], hold_name: &str) -> String {
    let orig = paths::display(rel);
    let hold = hold_rel_display(rel, hold_name);
    format!(
        "Revert could not verify the previous copy of {orig} at {hold}. Vibe Work left that file as it is. Check it before you remove it."
    )
}

fn mismatch_notice(record: &HoldRecord) -> String {
    let orig = paths::display(&record.rel_path);
    let hold = paths::display(&record.hold_rel_path);
    format!(
        "Revert found a different item at {hold} while looking for the previous copy of {orig}. The item was kept."
    )
}

fn unrestored_notice(record: &HoldRecord) -> String {
    let orig = paths::display(&record.rel_path);
    let hold = paths::display(&record.hold_rel_path);
    format!(
        "{hold} holds a previous copy of {orig} from an interrupted Revert, but it could not be restored."
    )
}

pub(super) enum FoundEntry {
    Missing,
    Mismatch,
    Unreadable,
    Matched {
        file: Option<File>,
        stat: EntryStat,
        len: u64,
        modified: Option<std::time::SystemTime>,
    },
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(super) fn symlink_identity(stat: EntryStat) -> Option<(u64, u64)> {
    stat.symlink_identity()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(super) fn symlink_identity(_stat: EntryStat) -> Option<(u64, u64)> {
    None
}

pub(super) fn inspect_recorded_entry(
    dir: &cap_std::fs::Dir,
    name: &OsStr,
    expected_identity: Option<(u64, u64)>,
    expected_symlink: Option<bool>,
) -> FoundEntry {
    let meta = match dir.symlink_metadata(name) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return FoundEntry::Missing,
        Err(_) => return FoundEntry::Unreadable,
    };
    let is_symlink = meta.file_type().is_symlink();
    if expected_symlink.is_some_and(|expected| expected != is_symlink)
        || (!is_symlink && !meta.is_file())
    {
        return FoundEntry::Mismatch;
    }
    let Some(expected_id) = expected_identity else {
        return FoundEntry::Unreadable;
    };
    let (file, stat) = if is_symlink {
        let Ok(stat) = stat_entry(dir, name) else {
            return FoundEntry::Unreadable;
        };
        match symlink_identity(stat) {
            Some(id) if id == expected_id => (None, stat),
            _ => return FoundEntry::Mismatch,
        }
    } else {
        let Ok(file) = open_held_file(dir, name) else {
            // The name was observed above, so a failed open cannot prove absence.
            return FoundEntry::Unreadable;
        };
        let Ok(handle_meta) = file.metadata() else {
            return FoundEntry::Unreadable;
        };
        if crate::read_fixed::validate_regular_metadata(&handle_meta).is_err() {
            return FoundEntry::Mismatch;
        }
        let Ok((actual_id, _)) = vw_platform::final_path::identity(&file) else {
            return FoundEntry::Unreadable;
        };
        if actual_id.components() != expected_id {
            return FoundEntry::Mismatch;
        }
        let Ok(stat) = stat_handle(&file) else {
            return FoundEntry::Unreadable;
        };
        (Some(file), stat)
    };
    FoundEntry::Matched {
        file,
        stat,
        len: meta.len(),
        modified: meta
            .modified()
            .ok()
            .map(cap_std::time::SystemTime::into_std),
    }
}

/// Recovery never removes a temporary entry. The recorded identity only says which entry Revert meant: after a
/// stop, a person can have edited that file in place or linked to it, and on Linux and macOS the final unlink
/// resolves the name again, so no check binds a removal to the entry Revert created. Whatever sits at the
/// recorded name (and is not the original now installed) is left where it is and logged: matching the record,
/// differing from it, unreadable, or with no identity recorded. The log says what was observed, never that the
/// entry is Revert's.
fn keep_recorded_temp(dir: &cap_std::fs::Dir, original: &OsStr, record: &HoldRecord) {
    let Some(temp_name) = &record.temp_name else {
        return;
    };
    let name = OsStr::new(temp_name);
    if !is_exact_temp_name(temp_name) || original.eq_ignore_ascii_case(name) {
        return;
    }
    let observed = match record.temp_identity {
        Some(temp_id) => match inspect_recorded_entry(dir, name, Some(temp_id), None) {
            FoundEntry::Missing => return,
            FoundEntry::Matched { file, stat, .. } => {
                if verify_entry_matches(dir, file.as_ref(), &stat, original).is_ok() {
                    // Another name of the original that is installed: not a leftover.
                    return;
                }
                "matches the recorded identity"
            }
            FoundEntry::Mismatch => "differs from the recorded identity",
            FoundEntry::Unreadable => "could not be read",
        },
        None => match dir.symlink_metadata(name) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return,
            Ok(_) => "has no recorded identity to compare",
            Err(_) => "could not be read",
        },
    };
    tracing::warn!(
        temp = %temp_name,
        path = %paths::display(&record.rel_path),
        observed,
        "changes: recovery left the entry at a recorded temporary name of an interrupted Revert as it is"
    );
}

fn original_resolved(dir: &cap_std::fs::Dir, original: &OsStr, record: &HoldRecord) -> bool {
    matches!(
        inspect_recorded_entry(
            dir,
            original,
            record.expected_identity,
            Some(record.held_is_symlink)
        ),
        FoundEntry::Matched { .. }
    ) || (record.temp_name.as_deref().is_some_and(is_exact_temp_name)
        && matches!(
            inspect_recorded_entry(dir, original, record.temp_identity, None),
            FoundEntry::Matched { .. }
        ))
}

pub(super) fn distinct_entries(dir: &cap_std::fs::Dir, first: &OsStr, second: &OsStr) -> bool {
    let Ok(entries) = dir.entries() else {
        return false;
    };
    let (mut first_seen, mut second_seen) = (false, false);
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let name = entry.file_name();
        first_seen |= name == first;
        second_seen |= name == second;
        if first_seen && second_seen {
            return true;
        }
    }
    false
}

fn recover_record(root: &CheckedRoot, path: &Path, record: &HoldRecord) -> Result<(), String> {
    let unverified = || unverified_notice(&record.rel_path, &record.hold_name);
    let (dir, original) = parent(root, &record.rel_path, false).map_err(|_| unverified())?;
    let hold = OsStr::new(&record.hold_name);
    if original.eq_ignore_ascii_case(hold) {
        return Err(journal_read_notice(path));
    }
    // Older versions also stored an identity read after the move, before verification.
    // Only the pre-move identity is authoritative, including when those two fields disagree.
    let entry = inspect_recorded_entry(
        &dir,
        hold,
        record.expected_identity,
        Some(record.held_is_symlink),
    );
    match entry {
        FoundEntry::Missing if original_resolved(&dir, &original, record) => {}
        FoundEntry::Missing | FoundEntry::Unreadable => return Err(unverified()),
        FoundEntry::Mismatch => return Err(mismatch_notice(record)),
        FoundEntry::Matched { file, stat, .. } => {
            let placed = if verify_entry_matches(&dir, file.as_ref(), &stat, &original).is_ok() {
                // A partly completed placement can leave two names for the same object.
                // Directory listings also distinguish two real names from aliases of one name.
                if !distinct_entries(&dir, &original, hold) {
                    return Err(unverified());
                }
                unlink_verified(&dir, file.as_ref(), &stat, hold)
            } else {
                place_verified(&dir, file.as_ref(), &stat, hold, &original)
            };
            if let Err(error) = placed {
                if verify_entry_matches(&dir, file.as_ref(), &stat, hold).is_err() {
                    return Err(unverified());
                }
                return Err(if error.kind() == io::ErrorKind::AlreadyExists {
                    kept_notice(record)
                } else {
                    unrestored_notice(record)
                });
            }
        }
    }
    keep_recorded_temp(&dir, &original, record);
    resolve_record(path)
}

fn journal_notice(path: &Path) -> ConflictNotice {
    ConflictNotice {
        paths: None,
        message: journal_read_notice(path),
    }
}

/// Recovers each recorded hold for the checked repository using anchored no-replace operations.
pub(crate) fn recover_with_notices(
    repo_root: &Path,
    root_identity: (u64, u64),
    session_dir: &SessionDir,
) -> Vec<ConflictNotice> {
    let holds_dir = session_dir.holds_dir();
    // With no journal directory, there cannot yet be a published record.
    match holds_dir.try_exists() {
        Ok(true) => {}
        Ok(false) => return Vec::new(),
        Err(_) => return vec![journal_notice(&holds_dir)],
    }
    let Ok(_lock) = lock_journal(&holds_dir) else {
        return vec![journal_notice(&holds_dir)];
    };
    let Ok(entries) = std::fs::read_dir(&holds_dir) else {
        return vec![journal_notice(&holds_dir)];
    };
    let mut notices = Vec::new();
    let mut record_paths = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) if entry.path().extension().is_some_and(|ext| ext == "json") => {
                record_paths.push(entry.path());
            }
            Ok(_) => {}
            Err(_) => {
                if notices.is_empty() {
                    notices.push(journal_notice(&holds_dir));
                }
            }
        }
    }
    record_paths.sort();
    let root = CheckedRoot::open(repo_root, root_identity);
    for path in record_paths {
        let Ok(bytes) = std::fs::read(&path) else {
            notices.push(journal_notice(&path));
            continue;
        };
        let Ok(record) = serde_json::from_slice::<HoldRecord>(&bytes) else {
            notices.push(journal_notice(&path));
            continue;
        };
        if record.repo_root != repo_root {
            continue;
        }
        if record.version != HOLD_VERSION
            || !is_exact_hold_name(&record.hold_name)
            || record.hold_rel_path != join_rel_sibling(&record.rel_path, &record.hold_name)
        {
            notices.push(journal_notice(&path));
            continue;
        }
        let recovery = if let Ok(root) = &root
            && record.root_identity == root_identity
        {
            recover_record(root, &path, &record)
        } else {
            Err(unverified_notice(&record.rel_path, &record.hold_name))
        };
        if let Err(message) = recovery {
            notices.push(ConflictNotice {
                paths: Some([record.rel_path, record.hold_rel_path]),
                message,
            });
        }
    }
    notices
}

/// Runs recovery and returns only the plain notice messages (for `Diff::notes` and `Baseline` hooks).
pub(crate) fn recover_notes(
    repo_root: &Path,
    root_identity: (u64, u64),
    session_dir: &SessionDir,
) -> Vec<String> {
    recover_with_notices(repo_root, root_identity, session_dir)
        .into_iter()
        .map(|n| n.message)
        .collect()
}

/// Refuses Revert of either path named by a pending recovery notice.
pub(crate) fn refuse_conflict(
    notices: &[ConflictNotice],
    file: &FileChange,
) -> Result<(), ChangesError> {
    if let Some(msg) = notices
        .iter()
        .find(|n| {
            n.paths.as_ref().is_some_and(|paths| {
                paths
                    .iter()
                    .any(|rel| *rel == file.raw_path || file.raw_old_path.as_ref() == Some(rel))
            })
        })
        .map(|n| n.message.clone())
    {
        return Err(ChangesError::Refused(msg));
    }
    Ok(())
}

/// Runs recovery for a baseline's repository and session directory.
pub(crate) fn recover_for_baseline(baseline: &crate::baseline::Baseline) -> Vec<ConflictNotice> {
    recover_with_notices(
        &baseline.repo().root,
        baseline.root_identity(),
        baseline.dir(),
    )
}
