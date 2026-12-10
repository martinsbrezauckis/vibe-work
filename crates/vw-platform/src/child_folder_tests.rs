//! A path from a record is accepted only as a plain, link-free folder directly inside the root.
//! Uses throwaway folders; links are symbolic links, or junctions on Windows without the privilege.

use std::path::{Path, PathBuf};

use super::{Child, judge, judge_with};

fn hex_name(name: &str) -> bool {
    name.len() == 8 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vw-child-folder-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A link at `link` to the folder `target` (a junction on Windows when symbolic links are not allowed).
fn link_dir(target: &Path, link: &Path) {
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

#[test]
fn only_a_plain_folder_directly_inside_the_root_with_an_accepted_name_passes() {
    let base = scratch("plain");
    let root = base.join("root");
    std::fs::create_dir_all(root.join("0123abcd")).unwrap();
    assert_eq!(judge(&root, &root.join("0123abcd"), hex_name), Child::Plain);
    // Gone: nothing to remove.
    assert_eq!(judge(&root, &root.join("deadbeef"), hex_name), Child::Gone);
    // A name the caller does not accept (a project folder's name, a file's name).
    std::fs::create_dir_all(root.join("project")).unwrap();
    assert!(matches!(
        judge(&root, &root.join("project"), hex_name),
        Child::Refused(_)
    ));
    // A file with an accepted name is no folder.
    std::fs::write(root.join("aaaaaaaa"), b"x").unwrap();
    assert!(matches!(
        judge(&root, &root.join("aaaaaaaa"), hex_name),
        Child::Refused(_)
    ));
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn a_sibling_of_the_root_a_deeper_folder_and_a_dotdot_path_are_refused() {
    let base = scratch("elsewhere");
    let root = base.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let sibling = base.join("0123abcd");
    std::fs::create_dir_all(&sibling).unwrap();
    assert!(matches!(
        judge(&root, &sibling, hex_name),
        Child::Refused(_)
    ));
    let other = base.join("other");
    std::fs::create_dir_all(other.join("0123abcd")).unwrap();
    assert!(matches!(
        judge(&root, &other.join("0123abcd"), hex_name),
        Child::Refused(_)
    ));
    std::fs::create_dir_all(root.join("deeper").join("0123abcd")).unwrap();
    assert!(matches!(
        judge(&root, &root.join("deeper").join("0123abcd"), hex_name),
        Child::Refused(_)
    ));
    // `..` leaves the root although the text starts with it.
    let sneaky = root.join("..").join("other").join("0123abcd");
    assert!(matches!(judge(&root, &sneaky, hex_name), Child::Refused(_)));
    assert!(sibling.exists() && other.join("0123abcd").exists());
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn a_link_is_refused_whatever_it_points_to_and_so_is_a_path_through_one() {
    let base = scratch("links");
    let root = base.join("root");
    let outside = base.join("outside");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep.txt"), b"x").unwrap();
    // A folder in the root that is a link to a folder outside it.
    link_dir(&outside, &root.join("0123abcd"));
    assert!(matches!(
        judge(&root, &root.join("0123abcd"), hex_name),
        Child::Refused(_)
    ));
    // A link in place of the root: the entry's parent is the link, not the root as it is spelled.
    std::fs::create_dir_all(outside.join("0123abcd")).unwrap();
    let aliased = base.join("alias");
    link_dir(&outside, &aliased);
    assert!(matches!(
        judge(&root, &aliased.join("0123abcd"), hex_name),
        Child::Refused(_)
    ));
    assert!(outside.join("keep.txt").exists());
    std::fs::remove_dir_all(&base).unwrap_or(());
}

#[test]
fn a_root_that_is_a_link_or_sits_in_one_refuses_every_entry() {
    let base = scratch("root-link");
    // A person's folder holding a folder named like a profile.
    let documents = base.join("documents");
    std::fs::create_dir_all(documents.join("0123abcd")).unwrap();
    std::fs::write(documents.join("0123abcd").join("keep.txt"), b"x").unwrap();
    // The configured root is a link to that folder: both the root and the entry resolve through it.
    let data = base.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let root = data.join("preview");
    link_dir(&documents, &root);
    assert!(matches!(
        judge(&root, &root.join("0123abcd"), hex_name),
        Child::Refused(_)
    ));
    // The folder that holds the root is a link (the root is a real folder inside what it points to).
    let real_data = base.join("real-data");
    std::fs::create_dir_all(real_data.join("preview").join("0123abcd")).unwrap();
    let linked_data = base.join("linked-data");
    link_dir(&real_data, &linked_data);
    let root = linked_data.join("preview");
    assert!(matches!(
        judge(&root, &root.join("0123abcd"), hex_name),
        Child::Refused(_)
    ));
    assert!(documents.join("0123abcd").join("keep.txt").exists());
    assert!(real_data.join("preview").join("0123abcd").exists());
    std::fs::remove_dir_all(&base).unwrap_or(());
}

#[test]
fn a_higher_ancestor_link_or_junction_refuses_the_entry() {
    let base = scratch("higher-ancestor-link");
    let real = base.join("real");
    let victim = real.join("nested/data/preview/0123abcd");
    std::fs::create_dir_all(&victim).unwrap();
    std::fs::write(victim.join("keep.txt"), b"person's file").unwrap();
    let alias = base.join("alias");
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
    let verdict = judge(&root, &root.join("0123abcd"), hex_name);
    #[cfg(unix)]
    std::fs::remove_file(&alias).unwrap();
    #[cfg(windows)]
    std::fs::remove_dir(&alias).unwrap();
    std::fs::remove_dir_all(&base).unwrap();
    assert!(matches!(verdict, Child::Refused(_)), "{verdict:?}");
}

/// A lookup that fails for a reason other than the path being absent says nothing about the entry: it is
/// `Unreadable` (a caller keeps its record for a later try), never `Refused` (a caller may drop the record). A lexical
/// refusal stays one whatever the lookups do.
#[test]
fn a_lookup_that_fails_is_unreadable_not_refused() {
    use std::io::{Error, ErrorKind};
    let base = scratch("lookup-fails");
    let root = base.join("root");
    let entry = root.join("0123abcd");
    std::fs::create_dir_all(&entry).unwrap();
    // `target` (the entry, the root, or the folder that holds the root) fails with `kind`.
    let failing = |target: &Path, kind: ErrorKind| {
        let target = target.to_path_buf();
        move |path: &Path| {
            if path == target.as_path() {
                Err(Error::from(kind))
            } else {
                std::fs::symlink_metadata(path)
            }
        }
    };
    for target in [&entry, &root, &base] {
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::Other,
            ErrorKind::TimedOut,
        ] {
            let verdict = judge_with(&root, &entry, hex_name, failing(target, kind));
            assert!(
                matches!(verdict, Child::Unreadable(_)),
                "{target:?} {kind:?}: {verdict:?}"
            );
        }
        // Absent is not a failure: there is nothing to keep.
        let verdict = judge_with(
            &root,
            &entry,
            hex_name,
            failing(target, ErrorKind::NotFound),
        );
        assert_eq!(verdict, Child::Gone, "{target:?}");
    }
    // The lookup works again: the same entry is plain.
    assert_eq!(
        judge_with(&root, &entry, hex_name, |path: &Path| {
            std::fs::symlink_metadata(path)
        }),
        Child::Plain
    );
    // A definite refusal does not wait for a lookup: every lookup failing changes nothing for these.
    let all_fail = |_: &Path| Err(Error::from(ErrorKind::PermissionDenied));
    std::fs::create_dir_all(root.join("project")).unwrap();
    for refused in [
        root.join("project"),
        base.join("0123abcd"),
        root.join("deeper").join("0123abcd"),
    ] {
        let verdict = judge_with(&root, &refused, hex_name, all_fail);
        assert!(
            matches!(verdict, Child::Refused(_)),
            "{refused:?}: {verdict:?}"
        );
    }
    std::fs::remove_dir_all(&base).unwrap();
}

/// The same with a real denial: a root that cannot be searched hides the entry from the lookup (skipped for a
/// privileged user, who can search it anyway).
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_searched_is_unreadable_and_plain_once_it_can() {
    use std::os::unix::fs::PermissionsExt as _;
    let base = scratch("no-search");
    let root = base.join("root");
    let entry = root.join("0123abcd");
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
    let denied = std::fs::symlink_metadata(&entry).is_err();
    let verdict = judge(&root, &entry, hex_name);
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    if denied {
        assert!(matches!(verdict, Child::Unreadable(_)), "{verdict:?}");
    }
    assert_eq!(judge(&root, &entry, hex_name), Child::Plain);
    std::fs::remove_dir_all(&base).unwrap();
}
