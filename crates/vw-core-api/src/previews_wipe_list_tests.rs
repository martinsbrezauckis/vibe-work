//! A list of website-data folders waiting for deletion that cannot be read is kept, never taken for an empty list.
//! Depends on the real retry and add paths and the std filesystem; no window.

use std::path::PathBuf;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vw-wipe-list-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The in-memory list of folders an earlier failed write could not record: empty.
fn none() -> std::sync::Mutex<Vec<PathBuf>> {
    std::sync::Mutex::new(Vec::new())
}

fn asides(dir: &std::path::Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().contains(".bad-"))
        })
        .collect()
}

#[test]
fn a_damaged_list_survives_the_start_retry_unchanged() {
    let dir = scratch("retry");
    let list = dir.join("wipe-pending.json");
    let profile = dir.join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(&list, b"[\"/some/profile\", broken").unwrap();
    super::retry_wipes(&list);
    assert_eq!(
        std::fs::read(&list).unwrap(),
        b"[\"/some/profile\", broken",
        "the damaged list was replaced or removed"
    );
    assert!(profile.exists(), "a folder outside the list was touched");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_damaged_list_is_moved_aside_before_new_folders_are_recorded() {
    let dir = scratch("add");
    let list = dir.join("wipe-pending.json");
    std::fs::write(&list, b"[\"/some/profile\", broken").unwrap();
    let fresh = dir.join("fresh-profile");
    super::add_wipes(&list, vec![fresh.clone()], &none());
    let aside = asides(&dir);
    assert_eq!(aside.len(), 1, "the damaged list is kept beside: {aside:?}");
    assert_eq!(
        std::fs::read(&aside[0]).unwrap(),
        b"[\"/some/profile\", broken"
    );
    let recorded: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    assert_eq!(recorded, vec![fresh], "the new list names the new folder");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_readable_list_gets_the_new_folders_added_and_an_absent_one_is_created() {
    let dir = scratch("plain");
    let list = dir.join("wipe-pending.json");
    let (first, second) = (dir.join("first"), dir.join("second"));
    super::add_wipes(&list, vec![first.clone()], &none());
    super::add_wipes(&list, vec![second.clone()], &none());
    let recorded: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    assert_eq!(recorded, vec![first, second]);
    assert_eq!(asides(&dir).len(), 0);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_list_that_cannot_be_written_is_reported_and_the_old_one_stays_whole() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch("unwritable");
    let list = dir.join("wipe-pending.json");
    let old = dir.join("old");
    super::record_wipes(&list, std::slice::from_ref(&old)).unwrap();
    let before = std::fs::read(&list).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let refused = super::record_wipes(&list, &[old.clone(), dir.join("new")]);
    let emptied = super::record_wipes(&list, &[]);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(refused.is_err(), "a refused write was reported as done");
    assert!(emptied.is_err(), "a refused removal was reported as done");
    assert_eq!(std::fs::read(&list).unwrap(), before);
    std::fs::remove_dir_all(&dir).unwrap();
}

const PROFILE: &str = "0123456789abcdef0123456789abcdef";
const LINKED: &str = "fedcba9876543210fedcba9876543210";

/// A link at `link` to the folder `target` (a junction on Windows when symbolic links are not allowed).
fn link_dir(target: &std::path::Path, link: &std::path::Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    if std::os::windows::fs::symlink_dir(target, link).is_err() {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .status()
            .unwrap();
        assert!(status.success());
    }
}

/// A folder `at` with one file in it.
fn folder_with_file(at: &std::path::Path) {
    std::fs::create_dir_all(at).unwrap();
    std::fs::write(at.join("keep.txt"), b"person's data").unwrap();
}

#[test]
fn a_forged_list_removes_only_a_real_profile_folder_of_the_app() {
    let dir = scratch("forged");
    let root = dir.join("preview");
    let list = root.join("wipe-pending.json");
    std::fs::create_dir_all(&root).unwrap();
    // A person's project, named by an absolute path.
    let project = dir.join("project");
    folder_with_file(&project);
    // A folder with the app's own name that sits beside the storage folder, not in it.
    let sibling = dir.join(PROFILE);
    folder_with_file(&sibling);
    // A link in the storage folder, named like a profile, to a folder outside it.
    let victim = dir.join("victim");
    folder_with_file(&victim);
    let linked = root.join(LINKED);
    link_dir(&victim, &linked);
    // A folder in the storage folder that is no profile.
    let notes = root.join("notes");
    folder_with_file(&notes);
    // A real profile folder.
    let valid = root.join(PROFILE);
    folder_with_file(&valid);
    let entries = [&project, &sibling, &linked, &notes, &valid];
    std::fs::write(&list, serde_json::to_vec(&entries).unwrap()).unwrap();
    super::retry_wipes(&list);
    for kept in [&project, &sibling, &victim, &notes] {
        assert!(kept.join("keep.txt").exists(), "{kept:?} was deleted");
    }
    assert!(
        std::fs::symlink_metadata(&linked).is_ok(),
        "the link itself was removed"
    );
    assert!(!valid.exists(), "a real profile folder was not wiped");
    assert!(
        !list.exists(),
        "every entry was dealt with, so no list stays"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_damaged_lists_valid_entries_are_carried_into_the_new_list() {
    let dir = scratch("carry");
    let root = dir.join("preview");
    std::fs::create_dir_all(&root).unwrap();
    let list = root.join("wipe-pending.json");
    // Two profile folders named in the list, one of them already gone; a folder outside the storage folder; a profile
    // that is a link; a cut-off tail.
    let waiting = root.join(PROFILE);
    folder_with_file(&waiting);
    let gone = root.join("11111111111111111111111111111111");
    let project = dir.join("project");
    folder_with_file(&project);
    let victim = dir.join("victim");
    folder_with_file(&victim);
    let linked = root.join(LINKED);
    link_dir(&victim, &linked);
    let damaged = format!(
        "[{}, {}, {}, {}, \"{}/cut-off",
        serde_json::to_string(&waiting).unwrap(),
        serde_json::to_string(&gone).unwrap(),
        serde_json::to_string(&project).unwrap(),
        serde_json::to_string(&linked).unwrap(),
        root.display()
    );
    std::fs::write(&list, damaged.as_bytes()).unwrap();
    let new = root.join("22222222222222222222222222222222");
    folder_with_file(&new);
    super::add_wipes(&list, vec![new.clone()], &none());
    let recorded: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    assert_eq!(
        recorded,
        vec![new.clone(), waiting.clone()],
        "the new list holds the new folder and the still valid entry of the damaged one"
    );
    let aside = asides(&root);
    assert_eq!(aside.len(), 1);
    assert_eq!(std::fs::read(&aside[0]).unwrap(), damaged.as_bytes());
    // Nothing outside was touched, and the next start wipes the carried folder.
    super::retry_wipes(&list);
    assert!(!waiting.exists() && !new.exists());
    assert!(project.join("keep.txt").exists() && victim.join("keep.txt").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_failed_first_write_keeps_the_folders_in_memory_and_records_them_with_the_next_wipe() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch("retry-write");
    let root = dir.join("preview");
    std::fs::create_dir_all(&root).unwrap();
    let list = root.join("wipe-pending.json");
    let (first, second) = (root.join(PROFILE), root.join(LINKED));
    let unrecorded = none();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o500)).unwrap();
    super::add_wipes(&list, vec![first.clone()], &unrecorded);
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!list.exists(), "the write was refused");
    assert_eq!(*unrecorded.lock().unwrap(), vec![first.clone()]);
    super::add_wipes(&list, vec![second.clone()], &unrecorded);
    let recorded: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    assert_eq!(recorded, vec![first, second]);
    assert!(unrecorded.lock().unwrap().is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_storage_folder_that_is_a_link_or_junction_gets_no_deletion() {
    let dir = scratch("root-link");
    // A person's folder that holds a folder named like a profile.
    let documents = dir.join("documents");
    folder_with_file(&documents.join(PROFILE));
    // The storage folder is a link to it, so the list is found there and `<storage>/<profile>` resolves into it.
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let root = data.join("preview");
    link_dir(&documents, &root);
    let list = root.join("wipe-pending.json");
    std::fs::write(&list, serde_json::to_vec(&[root.join(PROFILE)]).unwrap()).unwrap();
    super::retry_wipes(&list);
    assert!(
        documents.join(PROFILE).join("keep.txt").exists(),
        "a folder behind the link was deleted"
    );
    std::fs::remove_dir_all(&dir).unwrap_or(());
}

#[test]
fn a_higher_ancestor_link_or_junction_keeps_the_listed_folder() {
    let dir = scratch("higher-ancestor-link");
    let real = dir.join("real");
    let victim = real.join("nested/data/preview").join(PROFILE);
    folder_with_file(&victim);
    let alias = dir.join("alias");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&alias)
            .arg(&real)
            .status()
            .unwrap();
        assert!(status.success(), "a non-elevated junction was not created");
    }
    let root = alias.join("nested/data/preview");
    let list = root.join("wipe-pending.json");
    std::fs::write(&list, serde_json::to_vec(&[root.join(PROFILE)]).unwrap()).unwrap();
    super::retry_wipes(&list);
    let kept = victim.join("keep.txt").exists();
    #[cfg(unix)]
    std::fs::remove_file(&alias).unwrap();
    #[cfg(windows)]
    std::fs::remove_dir(&alias).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(kept, "a wipe followed a higher ancestor link or junction");
}

#[test]
fn every_set_aside_list_is_revisited_when_the_app_starts() {
    let dir = scratch("aside-start");
    let root = dir.join("preview");
    std::fs::create_dir_all(&root).unwrap();
    let list = root.join("wipe-pending.json");
    // Two set-aside lists: a cut-off array and a malformed non-array text that still names an active profile.
    let (waiting, other) = (root.join(PROFILE), root.join(LINKED));
    folder_with_file(&waiting);
    folder_with_file(&other);
    std::fs::write(
        root.join("wipe-pending.json.bad-1"),
        format!("[{}, \"cut", serde_json::to_string(&waiting).unwrap()),
    )
    .unwrap();
    std::fs::write(
        root.join("wipe-pending.json.bad-2"),
        format!("{{\"folders\": {}", serde_json::to_string(&other).unwrap()),
    )
    .unwrap();
    // The start: the asides are revisited (their valid entries join the list), then the list is worked off.
    super::add_wipes(&list, Vec::new(), &none());
    let recorded: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    assert_eq!(recorded.len(), 2);
    assert!(recorded.contains(&waiting) && recorded.contains(&other));
    super::retry_wipes(&list);
    assert!(!waiting.exists() && !other.exists());
    assert!(
        root.join("wipe-pending.json.bad-1").exists(),
        "an aside is never dropped"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn an_aside_that_cannot_be_read_stays_and_is_carried_once_it_can() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch("aside-unreadable");
    let root = dir.join("preview");
    std::fs::create_dir_all(&root).unwrap();
    let list = root.join("wipe-pending.json");
    let waiting = root.join(PROFILE);
    folder_with_file(&waiting);
    let aside = root.join("wipe-pending.json.bad-1");
    std::fs::write(&aside, serde_json::to_vec(&[&waiting]).unwrap()).unwrap();
    std::fs::set_permissions(&aside, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (new, later) = (
        root.join(LINKED),
        root.join("22222222222222222222222222222222"),
    );
    super::add_wipes(&list, vec![new.clone()], &none());
    let recorded: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    assert_eq!(recorded, vec![new.clone()], "nothing could be carried yet");
    assert!(aside.exists(), "an aside that cannot be read was dropped");
    std::fs::set_permissions(&aside, std::fs::Permissions::from_mode(0o600)).unwrap();
    super::add_wipes(&list, vec![later.clone()], &none());
    let recorded: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    assert_eq!(
        recorded,
        vec![new, later, waiting],
        "the aside's entry is carried once it can be read"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn wipes_added_at_the_same_moment_are_all_recorded() {
    let dir = scratch("concurrent");
    let list = dir.join("wipe-pending.json");
    let unrecorded = std::sync::Arc::new(none());
    let start = std::sync::Arc::new(std::sync::Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|thread| {
            let (list, unrecorded, start) = (list.clone(), unrecorded.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                for n in 0..25 {
                    let folder = PathBuf::from(format!("/wipes/{thread}-{n}"));
                    super::add_wipes(&list, vec![folder], &unrecorded);
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let recorded: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    assert_eq!(
        recorded.len(),
        200,
        "an entry was overwritten by a wipe added at the same moment"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An entry whose inspection fails for now (access denied, a busy disk) is no verdict on the folder: it stays on the
/// list for the next start and is wiped then, while an entry that definitely is no profile folder is dropped. Nothing
/// is deleted on the call whose lookup failed.
#[test]
fn an_entry_that_cannot_be_inspected_yet_stays_on_the_list_and_is_wiped_once_it_can_be() {
    let dir = scratch("inspect-fails");
    let root = dir.join("preview");
    let list = root.join("wipe-pending.json");
    std::fs::create_dir_all(&root).unwrap();
    let profile = root.join(PROFILE);
    folder_with_file(&profile);
    let notes = root.join("notes");
    folder_with_file(&notes);
    std::fs::write(&list, serde_json::to_vec(&[&notes, &profile]).unwrap()).unwrap();
    super::ENTRY_LOOKUPS_FAIL.with(|left| left.set(1));
    super::retry_wipes(&list);
    assert!(
        profile.join("keep.txt").exists(),
        "a folder whose inspection failed was deleted"
    );
    assert!(notes.join("keep.txt").exists(), "a non-profile was deleted");
    let kept: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    assert_eq!(
        kept,
        vec![profile.clone()],
        "the entry whose lookup failed stays, the definite refusal is dropped"
    );
    // The next start: the lookup works, the folder is wiped and the list is gone.
    super::retry_wipes(&list);
    assert!(!profile.exists(), "the kept entry was never wiped");
    assert!(!list.exists(), "nothing is left to remember");
    assert!(notes.join("keep.txt").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A set-aside list's entry whose inspection fails for now is carried into the list as well, so it is retried.
#[test]
fn a_set_asides_entry_that_cannot_be_inspected_yet_is_carried_and_wiped_later() {
    let dir = scratch("aside-inspect-fails");
    let root = dir.join("preview");
    std::fs::create_dir_all(&root).unwrap();
    let list = root.join("wipe-pending.json");
    let profile = root.join(PROFILE);
    folder_with_file(&profile);
    let aside = root.join("wipe-pending.json.bad-1");
    std::fs::write(&aside, serde_json::to_vec(&[&profile]).unwrap()).unwrap();
    super::ENTRY_LOOKUPS_FAIL.with(|left| left.set(1));
    super::add_wipes(&list, Vec::new(), &none());
    let carried: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    assert_eq!(carried, vec![profile.clone()], "the entry was not carried");
    assert!(profile.join("keep.txt").exists());
    super::retry_wipes(&list);
    assert!(!profile.exists(), "the carried entry was never wiped");
    std::fs::remove_dir_all(&dir).unwrap();
}
