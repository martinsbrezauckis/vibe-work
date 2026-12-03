//! The one file behind [`crate::RepairTarget::AppConfig`]: the app's own Vibe config, `config.toml` in its own Vibe
//! home. The window's Show file button gets it through `Host::open_config_file`.
//!
//! The file is fixed, so there is no argument to choose it with: nothing a page, a chat, an agent or Vibe wrote reaches
//! this code. The core checks the logical entry is a regular file, holds it, and checks its identity again; the
//! platform checks once more before dispatch. Replacing the home directory itself after that last check remains a
//! race: it requires write access to the home's parent, which the folder guard denies to agents.
//! Depends on: `Core` (the app's own Vibe home), `CoreError`. Called by: vw-host (`Host::open_config_file`).

use std::path::{Path, PathBuf};

use vw_platform::CheckedReveal;

use crate::{Core, CoreError, ErrorCode};

/// The file name of the app's own Vibe config.
const CONFIG_FILE: &str = "config.toml";

impl Core {
    /// The checked logical entry of the app's own Vibe config file, ready for the platform handoff.
    ///
    /// # Errors
    /// `notFound` when the file is missing; `denied` when the entry is a link, reparse point or non-regular file.
    pub fn own_config_file(&self) -> Result<CheckedConfigFile, CoreError> {
        CheckedConfigFile::new(&self.shared.instructions.own_home)
    }
}

/// A checked config file, held open so a later identity check cannot accept a replacement.
pub struct CheckedConfigFile {
    checked: CheckedReveal,
}

impl CheckedConfigFile {
    fn new(home: &Path) -> Result<Self, CoreError> {
        let path = config_file_in(home)?;
        let checked = CheckedReveal::open(path).map_err(|_| denied())?;
        Ok(Self { checked })
    }

    /// Recheck the confined path and file identity immediately before showing it.
    ///
    /// # Errors
    /// Returns a refusal when the file, path, identity or containing home changed.
    pub fn recheck(&self) -> Result<(), CoreError> {
        self.checked.recheck().map_err(|_| denied())
    }

    /// The still-held checked entry, for the platform handoff.
    #[must_use]
    pub fn reveal_target(&self) -> &CheckedReveal {
        &self.checked
    }
}

fn denied() -> CoreError {
    CoreError::new(
        ErrorCode::Denied,
        "Vibe Work did not open its config file, because it is not an ordinary file inside Vibe Work's own folder. Nothing was changed.",
    )
}

fn config_file_in(home: &Path) -> Result<PathBuf, CoreError> {
    let missing = || {
        CoreError::new(
            ErrorCode::NotFound,
            "Vibe Work could not find its config file, so there is nothing to open. Nothing was changed.",
        )
    };
    #[cfg(windows)]
    if home
        .to_str()
        .and_then(vw_platform::windows_local_drive_path)
        .is_none()
    {
        return Err(denied());
    }
    let meta = std::fs::symlink_metadata(home).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            missing()
        } else {
            denied()
        }
    })?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(denied());
        }
    }
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(denied());
    }
    let file = home.join(CONFIG_FILE);
    let meta = std::fs::symlink_metadata(&file).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            missing()
        } else {
            denied()
        }
    })?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(denied());
        }
    }
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(denied());
    }
    Ok(file)
}

#[cfg(test)]
#[path = "config_repair_target_tests.rs"]
mod repair_target_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_file_in_the_home_is_the_target() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("vibe-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.toml"), "active_model = \"x\"\n").unwrap();
        let target = config_file_in(&home).unwrap();
        assert_eq!(target, home.join("config.toml"));
    }

    #[test]
    fn a_missing_file_or_home_is_not_found() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("vibe-home");
        assert_eq!(config_file_in(&home).unwrap_err().code, ErrorCode::NotFound);
        std::fs::create_dir_all(&home).unwrap();
        let error = config_file_in(&home).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        assert!(error.message.ends_with("Nothing was changed."), "{error}");
    }

    #[test]
    fn replacement_after_check_is_refused_before_reveal() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("vibe-home");
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join("config.toml");
        std::fs::write(&path, "old").unwrap();
        let checked = CheckedConfigFile::new(&home).unwrap();
        checked.recheck().unwrap();
        std::fs::rename(&path, home.join("old.toml")).unwrap();
        std::fs::write(&path, "new").unwrap();
        assert_eq!(checked.recheck().unwrap_err().code, ErrorCode::Denied);
    }

    #[test]
    fn a_folder_named_config_toml_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("vibe-home");
        std::fs::create_dir_all(home.join("config.toml")).unwrap();
        let error = config_file_in(&home).unwrap_err();
        assert_eq!(error.code, ErrorCode::Denied);
        assert!(error.message.ends_with("Nothing was changed."), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn linked_configured_home_is_refused_even_if_target_is_ordinary() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("config.toml"), "old").unwrap();
        let home = root.path().join("home");
        std::os::unix::fs::symlink(&target, &home).unwrap();
        assert_eq!(
            CheckedConfigFile::new(&home).err().unwrap().code,
            ErrorCode::Denied
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_to_files_inside_or_outside_the_home_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("vibe-home");
        std::fs::create_dir_all(&home).unwrap();
        let outside = root.path().join("elsewhere.toml");
        std::fs::write(&outside, "x = 1\n").unwrap();
        std::os::unix::fs::symlink(&outside, home.join("config.toml")).unwrap();
        let error = config_file_in(&home).unwrap_err();
        assert_eq!(error.code, ErrorCode::Denied, "{error}");

        // An in-home target is still a link, not the logical regular entry.
        std::fs::remove_file(home.join("config.toml")).unwrap();
        let inside = home.join("real.toml");
        std::fs::write(&inside, "x = 1\n").unwrap();
        std::os::unix::fs::symlink(&inside, home.join("config.toml")).unwrap();
        assert_eq!(config_file_in(&home).unwrap_err().code, ErrorCode::Denied);

        // A dangling link is refused rather than treated as a missing entry.
        std::fs::remove_file(home.join("config.toml")).unwrap();
        std::os::unix::fs::symlink(root.path().join("gone.toml"), home.join("config.toml"))
            .unwrap();
        assert_eq!(config_file_in(&home).unwrap_err().code, ErrorCode::Denied);
    }
}
