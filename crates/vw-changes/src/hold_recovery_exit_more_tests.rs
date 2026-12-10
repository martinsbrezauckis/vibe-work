/// Runs recovery for the fixture and returns the log lines it wrote.
fn recover_logged(f: &Fixture) -> Vec<String> {
    let (notes, events) = crate::test_logs::capture(|| f.recover());
    assert_eq!(notes, Vec::<String>::new());
    events
}

fn assert_logged_neutrally(events: &[String], observed: &str) {
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].contains(TEMP), "{events:?}");
    assert!(events[0].contains("recorded temporary name"), "{events:?}");
    assert!(events[0].contains(observed), "{events:?}");
    // Recovery proves nothing about who made the entry: the log must not call it Revert's.
    assert!(!events[0].contains("its own"), "{events:?}");
    assert!(!events[0].contains("Revert's"), "{events:?}");
}

#[test]
fn recovery_logs_the_entry_at_a_recorded_temporary_name_whatever_it_is() {
    // The identity matches the record, differs from it, or was never recorded: the entry is left alone and
    // logged each time, without saying whose it is.
    for (case, observed) in [
        ("matches", "matches the recorded identity"),
        ("differs", "differs from the recorded identity"),
        ("none", "has no recorded identity"),
    ] {
        let mut f = Fixture::new();
        std::fs::write(f.repo.join(TEMP), OTHER).unwrap();
        f.record.temp_name = Some(TEMP.into());
        let (dev, ino) = identity(&f.repo.join(TEMP));
        f.record.temp_identity = match case {
            "matches" => Some((dev, ino)),
            "differs" => Some((dev, ino ^ 1)),
            _ => None,
        };
        f.save();
        let events = recover_logged(&f);
        assert_logged_neutrally(&events, observed);
        assert_eq!(std::fs::read(f.repo.join(TEMP)).unwrap(), OTHER);
    }
}

#[cfg(unix)]
#[test]
fn recovery_logs_a_recorded_temporary_entry_it_cannot_read() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut f = Fixture::new();
    std::fs::write(f.repo.join(TEMP), OTHER).unwrap();
    f.record.temp_name = Some(TEMP.into());
    f.record.temp_identity = Some(identity(&f.repo.join(TEMP)));
    f.save();
    std::fs::set_permissions(f.repo.join(TEMP), std::fs::Permissions::from_mode(0o000)).unwrap();
    let events = recover_logged(&f);
    std::fs::set_permissions(f.repo.join(TEMP), std::fs::Permissions::from_mode(0o644)).unwrap();
    if std::fs::File::open(f.repo.join(TEMP)).is_ok() && !events[0].contains("could not be read") {
        // Running as root: mode 000 does not stop the open, so the entry reads as a match.
        eprintln!("NOT RUN: the mode 000 temporary file could be opened (root)");
        return;
    }
    assert_logged_neutrally(&events, "could not be read");
    assert_eq!(std::fs::read(f.repo.join(TEMP)).unwrap(), OTHER);
}

#[test]
fn recovery_logs_nothing_for_a_recorded_temporary_name_that_is_gone() {
    let mut f = Fixture::new();
    f.record.temp_name = Some(TEMP.into());
    f.record.temp_identity = Some((1, 1));
    f.save();
    assert_eq!(recover_logged(&f), Vec::<String>::new());
}

#[cfg(unix)]
#[test]
fn valid_symlink_hold_restores_with_recorded_identity() {
    use std::os::unix::fs::MetadataExt as _;

    let mut f = Fixture::new();
    std::fs::remove_file(f.repo.join(HOLD)).unwrap();
    std::os::unix::fs::symlink("target", f.repo.join(HOLD)).unwrap();
    let meta = std::fs::symlink_metadata(f.repo.join(HOLD)).unwrap();
    f.record.expected_identity = Some((meta.dev(), meta.ino()));
    f.record.held_is_symlink = true;
    f.record.held_len = Some(meta.len());
    f.save();
    assert_eq!(f.recover(), Vec::<String>::new());
    assert_eq!(
        std::fs::read_link(f.repo.join(ORIGINAL)).unwrap(),
        Path::new("target")
    );
    assert!(std::fs::symlink_metadata(f.repo.join(HOLD)).is_err());
    assert!(!f.journal().exists());
}

#[cfg(unix)]
#[test]
fn recovery_placement_failure_reports_verified_copy_and_keeps_record() {
    use std::os::unix::fs::PermissionsExt as _;

    let f = Fixture::new();
    f.save();
    std::fs::set_permissions(&f.repo, std::fs::Permissions::from_mode(0o555)).unwrap();
    let notes = f.recover();
    std::fs::set_permissions(&f.repo, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        notes,
        vec![format!(
            "{HOLD} holds a previous copy of {ORIGINAL} from an interrupted Revert, but it could not be restored."
        )]
    );
    assert!(f.journal().is_file());
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
    assert!(!f.repo.join(ORIGINAL).exists());
}

#[cfg(unix)]
#[test]
fn failed_journal_removal_after_restore_reports_journal() {
    use std::os::unix::fs::PermissionsExt as _;

    let f = Fixture::new();
    f.save();
    let dir = f.session.holds_dir();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let notes = f.recover();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        notes,
        vec![format!(
            "Revert could not remove recovery information at {}.",
            f.journal().display()
        )]
    );
    assert!(f.journal().is_file());
    assert_eq!(std::fs::read(f.repo.join(ORIGINAL)).unwrap(), PREVIOUS);
    assert!(!f.repo.join(HOLD).exists());
    assert_eq!(f.recover(), Vec::<String>::new());
    assert!(!f.journal().exists());
}

#[test]
fn journal_cannot_treat_the_original_as_a_duplicate_hold() {
    let mut f = Fixture::new();
    f.record.rel_path = HOLD.as_bytes().into();
    f.save();
    assert_eq!(
        f.recover(),
        vec![format!(
            "Revert could not read its recovery information at {}. A previous copy of a file may still be kept in that folder.",
            f.journal().display()
        )]
    );
    assert!(f.journal().is_file());
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
}

#[cfg(unix)]
#[test]
fn recorded_symlink_type_does_not_accept_a_regular_file() {
    let mut f = Fixture::new();
    f.record.held_is_symlink = true;
    f.save();
    f.assert_mismatch();
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
    assert!(!f.repo.join(ORIGINAL).exists());
}

#[test]
fn unavailable_journal_lock_is_reported_without_reading_project_entries() {
    let f = Fixture::new();
    f.save();
    let dir = f.session.holds_dir();
    std::fs::create_dir(dir.with_extension("lock")).unwrap();
    assert_eq!(
        f.recover(),
        vec![format!(
            "Revert could not read its recovery information at {}. A previous copy of a file may still be kept in that folder.",
            dir.display()
        )]
    );
    assert!(f.journal().is_file());
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
    assert!(!f.repo.join(ORIGINAL).exists());
}

#[test]
fn record_for_already_placed_temp_never_removes_the_installed_entry() {
    let mut f = Fixture::new();
    std::fs::write(f.repo.join(TEMP), OTHER).unwrap();
    f.record.temp_name = Some(TEMP.into());
    f.record.temp_identity = Some(identity(&f.repo.join(TEMP)));
    f.save();
    std::fs::hard_link(f.repo.join(TEMP), f.repo.join(ORIGINAL)).unwrap();
    std::fs::remove_file(f.repo.join(HOLD)).unwrap();
    assert_eq!(f.recover(), Vec::<String>::new());
    assert_eq!(std::fs::read(f.repo.join(ORIGINAL)).unwrap(), OTHER);
    assert_eq!(std::fs::read(f.repo.join(TEMP)).unwrap(), OTHER);
    assert!(!f.journal().exists());
}

#[test]
fn normal_guard_abandons_an_unattempted_move_without_touching_entries() {
    let f = Fixture::new();
    let original = f.repo.join(ORIGINAL);
    std::fs::write(&original, OTHER).unwrap();
    let guard = crate::hold_recovery::JournalGuard::begin(
        &f.session,
        &f.repo,
        f.record.root_identity,
        ORIGINAL.as_bytes(),
        HOLD,
        None,
        Some(identity(&original)),
        false,
        Some(OTHER.len() as u64),
    )
    .unwrap();
    let _finished = guard.finish();
    assert_eq!(std::fs::read(original).unwrap(), OTHER);
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
    assert_eq!(std::fs::read_dir(f.session.holds_dir()).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn missing_hold_with_unreadable_original_keeps_record() {
    use std::os::unix::fs::PermissionsExt as _;

    let f = Fixture::new();
    f.save();
    let original = f.repo.join(ORIGINAL);
    std::fs::rename(f.repo.join(HOLD), &original).unwrap();
    std::fs::set_permissions(&original, std::fs::Permissions::from_mode(0o000)).unwrap();
    let notes = f.recover();
    std::fs::set_permissions(&original, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        notes,
        vec![format!(
            "Revert could not verify the previous copy of {ORIGINAL} at {HOLD}. Vibe Work left that file as it is. Check it before you remove it."
        )]
    );
    assert!(f.journal().is_file());
    assert_eq!(std::fs::read(original).unwrap(), PREVIOUS);
}

#[cfg(unix)]
#[test]
fn readonly_journal_folder_keeps_normal_guard_record_and_names_it() {
    use std::os::unix::fs::PermissionsExt as _;

    let f = Fixture::new();
    let guard = crate::hold_recovery::JournalGuard::begin(
        &f.session,
        &f.repo,
        f.record.root_identity,
        ORIGINAL.as_bytes(),
        HOLD,
        None,
        f.record.expected_identity,
        false,
        f.record.held_len,
    )
    .unwrap();
    let dir = f.session.holds_dir();
    let path = std::fs::read_dir(&dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let outcome = guard.finish();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Normalize the historical guard's return type for this red fixture.
    let outcome = format!("{outcome:?}");
    assert!(outcome.contains("Revert could not remove recovery information at"));
    assert!(outcome.contains(&path.display().to_string()));
    assert!(path.is_file());
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
}

#[test]
fn failed_placement_with_unverified_snapshot_keeps_record_and_entries() {
    let f = Fixture::new();
    f.save();
    let other = f.scratch.join("metadata-fixture");
    std::fs::write(&other, OTHER).unwrap();
    let file = std::fs::File::open(other).unwrap();
    let stat = vw_platform::fs_no_replace::stat_handle(&file).unwrap();
    super::NEXT_HANDLE_STAT.set(Some(stat));
    f.assert_kept(ORIGINAL, HOLD);
    assert_eq!(super::NEXT_HANDLE_STAT.take(), None);
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
    assert!(!f.repo.join(ORIGINAL).exists());
}

#[test]
fn mismatches_report_the_hold_even_when_an_entry_is_at_the_original() {
    for own_original in [true, false] {
        let f = Fixture::new();
        let original = f.repo.join(ORIGINAL);
        let hold = f.repo.join(HOLD);
        let independent = f.scratch.join("independent");
        std::fs::write(&independent, OTHER).unwrap();
        f.save();
        if own_original {
            std::fs::rename(&hold, &original).unwrap();
        } else {
            std::fs::write(&original, b"occupied").unwrap();
            std::fs::remove_file(&hold).unwrap();
        }
        let original_bytes = std::fs::read(&original).unwrap();
        std::fs::rename(&independent, &hold).unwrap();
        f.assert_mismatch();
        assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
        assert_eq!(std::fs::read(&hold).unwrap(), OTHER);

        std::fs::remove_file(&hold).unwrap();
        std::fs::create_dir(&hold).unwrap();
        f.assert_mismatch();
        assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
        assert!(hold.is_dir());
    }
}

#[test]
fn unreadable_hold_reports_location_for_each_original_state() {
    for original_bytes in [None, Some(PREVIOUS), Some(OTHER)] {
        let f = Fixture::new();
        f.save();
        let original = f.repo.join(ORIGINAL);
        if original_bytes == Some(PREVIOUS) {
            std::fs::hard_link(f.repo.join(HOLD), &original).unwrap();
        } else if let Some(bytes) = original_bytes {
            std::fs::write(&original, bytes).unwrap();
        }
        super::FAIL_NEXT_HANDLE_STAT.set(true);
        f.assert_kept(ORIGINAL, HOLD);
        assert!(!super::FAIL_NEXT_HANDLE_STAT.get());
        assert_eq!(std::fs::read(original).ok().as_deref(), original_bytes);
        assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
    }
}

#[test]
fn duplicate_cleanup_requires_two_names_reported_by_the_directory() {
    use std::ffi::OsStr;

    let f = Fixture::new();
    let dir = cap_std::fs::Dir::open_ambient_dir(&f.repo, cap_std::ambient_authority()).unwrap();
    let hold = OsStr::new(HOLD);
    let alias = HOLD.to_ascii_uppercase();
    assert!(!crate::hold_recovery::distinct_entries(
        &dir,
        hold,
        OsStr::new(&alias)
    ));
    std::fs::hard_link(f.repo.join(HOLD), f.repo.join(ORIGINAL)).unwrap();
    assert!(crate::hold_recovery::distinct_entries(
        &dir,
        hold,
        OsStr::new(ORIGINAL)
    ));
}
