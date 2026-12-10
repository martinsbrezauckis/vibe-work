//! Per-project git settings: the commit message instruction, the credit-line switch and the "Run this
//! repository's commit hooks" switch, kept per repository (the main working tree's root, so a session copy and
//! the folder share them) in one user-only JSON file in the app data (`<changes dir>/git/settings.json`).
//!
//! Depends on: vw-platform (`replace_private`), `git_cmd::GitHub` (the folder), `git_view::GitSettings`. Called by:
//! `git_cmd`.
//! Invariants: the file is replaced atomically; a missing file means the defaults, silently; a file that exists but
//! cannot be read also gives the defaults but is reported as damaged (`Loaded::damaged`), so the person is told the
//! shown choices are not saved ones; saves refuse to replace a damaged file, preserving other repositories' settings
//! and the file itself; keys are the repository root as text.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::error::{CoreError, ErrorCode};
use crate::git_cmd::GitHub;
use crate::git_view::GitSettings;

const FILE: &str = "settings.json";

/// What reading the settings of one repository found.
pub(crate) struct Loaded {
    /// The saved settings, or the defaults when none were saved or the file cannot be read.
    pub(crate) settings: GitSettings,
    /// The file exists but cannot be read, so `settings` are the defaults and not saved choices. The file is kept.
    pub(crate) damaged: bool,
}

/// The settings file, when the app keeps one.
pub(crate) fn file(git: &GitHub) -> Option<PathBuf> {
    git.root.as_ref().map(|root| root.join(FILE))
}

/// The sentence for a file that exists but cannot be read: what is shown instead, what happened to the file, what to do.
pub(crate) fn damaged_text(file: &Path) -> String {
    format!(
        "Vibe Work could not read its saved Git settings, so the commit hook and credit choices shown are the defaults. The file {} was kept unchanged: fix or remove it.",
        file.display()
    )
}

fn read_all(git: &GitHub) -> (BTreeMap<String, GitSettings>, bool) {
    let Some(file) = file(git) else {
        return (BTreeMap::new(), false);
    };
    match std::fs::read(&file) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(all) => (all, false),
            Err(error) => {
                tracing::warn!(%error, "git settings unreadable: defaults used");
                (BTreeMap::new(), true)
            }
        },
        // No file yet: nothing was ever saved, which is not a problem.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (BTreeMap::new(), false),
        Err(error) => {
            tracing::warn!(%error, "git settings not readable: defaults used");
            (BTreeMap::new(), true)
        }
    }
}

fn read_all_for_save(file: &Path) -> Result<BTreeMap<String, GitSettings>, CoreError> {
    let unreadable = |error: &dyn std::fmt::Display| {
        tracing::warn!(%error, "git settings not saved: the file cannot be read");
        CoreError::new(
            ErrorCode::Internal,
            format!(
                "Vibe Work could not read its saved Git settings, so nothing was saved and the file {} was kept. Fix or remove it, then try again.",
                file.display()
            ),
        )
    };
    match std::fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| unreadable(&error)),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && std::fs::symlink_metadata(file).is_err_and(|metadata_error| {
                    metadata_error.kind() == std::io::ErrorKind::NotFound
                }) =>
        {
            Ok(BTreeMap::new())
        }
        Err(error) => Err(unreadable(&error)),
    }
}

/// The settings of the repository at `main_root` (defaults when none were saved or the file cannot be read).
pub(crate) fn load(git: &GitHub, main_root: &Path) -> Loaded {
    let (mut all, damaged) = read_all(git);
    Loaded {
        settings: all
            .remove(&main_root.to_string_lossy().into_owned())
            .unwrap_or_default(),
        damaged,
    }
}

/// Saves the settings of the repository at `main_root`.
///
/// # Errors
/// `internal`, in plain words, when the existing file cannot be read (it is kept) or the replacement cannot be
/// written.
pub(crate) fn save(
    git: &GitHub,
    main_root: &Path,
    settings: &GitSettings,
) -> Result<(), CoreError> {
    let folder = git.folder(".")?;
    let path = file(git).unwrap_or_else(|| folder.join(FILE));
    let mut all = read_all_for_save(&path)?;
    all.insert(main_root.to_string_lossy().into_owned(), settings.clone());
    let not_saved = |error: &dyn std::fmt::Display| {
        tracing::warn!(%error, "git settings not saved: the file cannot be written");
        CoreError::new(
            ErrorCode::Internal,
            "Vibe Work could not save its Git settings. Nothing was changed. Try again.",
        )
    };
    let bytes = serde_json::to_vec_pretty(&all).map_err(|error| not_saved(&error))?;
    vw_platform::replace_private(&path, &bytes).map_err(|error| not_saved(&error))
}

#[cfg(test)]
#[path = "git_settings_damage_tests.rs"]
mod damage_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_one_repository_does_not_replace_a_damaged_settings_file() {
        let root = tempfile::tempdir().unwrap();
        let git = GitHub::new(Some(root.path()));
        let file = root.path().join("git/settings.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let damaged = b"{damaged settings";
        std::fs::write(&file, damaged).unwrap();

        let result = save(&git, Path::new("/project/second"), &GitSettings::default());

        assert!(
            result.is_err(),
            "a damaged shared store must refuse the save"
        );
        assert_eq!(std::fs::read(file).unwrap(), damaged);
    }

    #[test]
    fn saving_one_repository_preserves_another_repository() {
        let root = tempfile::tempdir().unwrap();
        let git = GitHub::new(Some(root.path()));
        let first = Path::new("/project/first");
        let second = Path::new("/project/second");
        let kept = GitSettings {
            instruction: "Keep the first repository".into(),
            ..GitSettings::default()
        };
        save(&git, first, &kept).unwrap();

        save(&git, second, &GitSettings::default()).unwrap();

        assert_eq!(load(&git, first).settings, kept);
    }
}
