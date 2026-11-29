//! Per-project git settings: the commit message instruction, the credit-line switch and the "Run this
//! repository's commit hooks" switch, kept per repository (the main working tree's root, so a session copy and
//! the folder share them) in one user-only JSON file in the app data (`<changes dir>/git/settings.json`).
//!
//! Depends on: vw-platform (`replace_private`), `git_cmd::GitHub` (the folder), `git_view::GitSettings`. Called by:
//! `git_cmd`.
//! Invariants: the file is replaced atomically; reads use defaults when an existing file is unreadable, but saves
//! refuse to replace it, preserving other repositories' settings; keys are the repository root as text.

use std::collections::BTreeMap;
use std::path::Path;

use crate::error::{CoreError, ErrorCode};
use crate::git_cmd::GitHub;
use crate::git_view::GitSettings;

const FILE: &str = "settings.json";

fn read_all(git: &GitHub) -> BTreeMap<String, GitSettings> {
    let Some(root) = git.root.as_ref() else {
        return BTreeMap::new();
    };
    match std::fs::read(root.join(FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            tracing::warn!(%error, "git settings unreadable: defaults used");
            BTreeMap::new()
        }),
        Err(_) => BTreeMap::new(),
    }
}

fn read_all_for_save(file: &Path) -> Result<BTreeMap<String, GitSettings>, CoreError> {
    match std::fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| CoreError::new(ErrorCode::Internal, format!("git settings: {error}"))),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && std::fs::symlink_metadata(file).is_err_and(|metadata_error| {
                    metadata_error.kind() == std::io::ErrorKind::NotFound
                }) =>
        {
            Ok(BTreeMap::new())
        }
        Err(error) => Err(CoreError::new(
            ErrorCode::Internal,
            format!("git settings: {error}"),
        )),
    }
}

/// The settings of the repository at `main_root` (defaults when none were saved).
pub(crate) fn load(git: &GitHub, main_root: &Path) -> GitSettings {
    read_all(git)
        .remove(&main_root.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Saves the settings of the repository at `main_root`.
///
/// # Errors
/// `internal` when the existing file cannot be read or the replacement cannot be written.
pub(crate) fn save(
    git: &GitHub,
    main_root: &Path,
    settings: &GitSettings,
) -> Result<(), CoreError> {
    let folder = git.folder(".")?;
    let mut all = read_all_for_save(&folder.join(FILE))?;
    all.insert(main_root.to_string_lossy().into_owned(), settings.clone());
    let bytes = serde_json::to_vec_pretty(&all)
        .map_err(|e| CoreError::new(ErrorCode::Internal, format!("git settings: {e}")))?;
    vw_platform::replace_private(&folder.join(FILE), &bytes)
        .map_err(|e| CoreError::new(ErrorCode::Internal, format!("git settings: {e}")))
}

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

        assert_eq!(load(&git, first), kept);
    }
}
