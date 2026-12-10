use super::*;

const DAMAGED: &[u8] = b"{damaged settings";

fn damaged_store() -> (tempfile::TempDir, GitHub, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let git = GitHub::new(Some(root.path()));
    // Joined per component so the expected path uses the platform separator, as the app's own message does.
    let file = root.path().join("git").join("settings.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, DAMAGED).unwrap();
    (root, git, file)
}

#[test]
fn a_missing_file_gives_the_defaults_and_is_not_a_problem() {
    let root = tempfile::tempdir().unwrap();
    let git = GitHub::new(Some(root.path()));
    let loaded = load(&git, Path::new("/project/first"));
    assert_eq!(loaded.settings, GitSettings::default());
    assert!(!loaded.damaged);
}

#[test]
fn a_saved_file_is_not_damaged() {
    let root = tempfile::tempdir().unwrap();
    let git = GitHub::new(Some(root.path()));
    let first = Path::new("/project/first");
    let kept = GitSettings {
        credit: true,
        ..GitSettings::default()
    };
    save(&git, first, &kept).unwrap();
    let loaded = load(&git, first);
    assert_eq!(loaded.settings, kept);
    assert!(!loaded.damaged);
}

#[test]
fn a_file_that_cannot_be_read_gives_the_defaults_says_so_and_stays_as_it_is() {
    let (_root, git, file) = damaged_store();
    let loaded = load(&git, Path::new("/project/first"));
    assert_eq!(loaded.settings, GitSettings::default());
    assert!(
        loaded.damaged,
        "the defaults must not pass for saved choices"
    );
    assert_eq!(std::fs::read(&file).unwrap(), DAMAGED);
    assert_eq!(
        damaged_text(&file),
        format!(
            "Vibe Work could not read its saved Git settings, so the commit hook and credit choices shown are the defaults. The file {} was kept unchanged: fix or remove it.",
            file.display()
        )
    );
}

#[test]
fn a_refused_save_says_what_happened_what_is_unchanged_and_what_to_do() {
    let (_root, git, file) = damaged_store();
    let error = save(&git, Path::new("/project/second"), &GitSettings::default()).unwrap_err();
    assert_eq!(
        error.message,
        format!(
            "Vibe Work could not read its saved Git settings, so nothing was saved and the file {} was kept. Fix or remove it, then try again.",
            file.display()
        )
    );
    assert!(!error.message.contains("expected"), "no parser text");
    assert_eq!(std::fs::read(&file).unwrap(), DAMAGED);
}
