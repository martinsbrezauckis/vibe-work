//! The app's one vault selection record and discovery across its private vault and two shared layouts.
//!
//! Depends on `layout`, `repo` and `private_location`; called by `Vault`. Startup relocates the older
//! private profile with verification before rewriting its choice; shared choices remain binding.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use vw_platform::sync::LockRecover;

use serde::{Deserialize, Serialize};

use crate::error::VaultError;
use crate::layout::{Detected, LocalVault, detect};
use crate::location::VaultLocation;
use crate::private_location::{Migration, check_path, private_vault_dir};
use crate::repo::{create_private_dir_all, write_synced};
use crate::vault::VaultKind;

/// Private vault folders this process is creating right now. Creation writes repository data before its profile,
/// so a status read in between must see "not created yet", not damage. After a crash nothing is listed here, and
/// leftover data without a profile is still refused as damaged.
static CREATING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// Marks one private folder as being created until dropped.
pub(crate) struct Creating(PathBuf);

impl Creating {
    /// `None` while another creation of the same folder is running.
    pub(crate) fn begin(dir: &Path) -> Option<Self> {
        let mut creating = CREATING.lock_or_recover();
        creating
            .insert(dir.to_owned())
            .then(|| Self(dir.to_owned()))
    }
}

impl Drop for Creating {
    fn drop(&mut self) {
        CREATING.lock_or_recover().remove(&self.0);
    }
}

fn being_created(dir: &Path) -> bool {
    CREATING.lock_or_recover().contains(dir)
}

/// Ordinary file-manager metadata that the operating system adds to any folder it shows. Never vault data.
fn is_system_metadata(name: &str) -> bool {
    matches!(name, ".DS_Store" | "Thumbs.db" | "desktop.ini") || name.starts_with("._")
}

/// Whether a profile-less private folder holds anything that may be vault data. Ordinary-file system metadata is
/// ignored; every other entry (a folder, a link, a temp-looking name, anything) counts as possible vault data.
/// Nothing is ever deleted or moved here: a name match alone is no proof that a file is the app's.
fn holds_vault_data(entries: std::fs::ReadDir) -> bool {
    let mut unknown = false;
    for entry in entries {
        let Ok(entry) = entry else { return true };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            unknown = true;
            continue;
        };
        // Only an ordinary file may be metadata; a folder or link with such a name is unknown.
        let plain_file = entry.file_type().is_ok_and(|kind| kind.is_file());
        if plain_file && is_system_metadata(name) {
            continue;
        }
        unknown = true;
    }
    unknown
}

fn private_vault_name() -> &'static str {
    vw_vocabulary::label("vaultKinds", "vibeWork")
}

/// The separate private profile, older location and install's selection record.
pub(crate) struct ManagedVault {
    pub(crate) private_dir: PathBuf,
    pub(crate) legacy_dir: PathBuf,
    selection_path: PathBuf,
}

/// A local vault the app can offer to the user.
pub(crate) struct AvailableVault {
    pub(crate) kind: VaultKind,
    pub(crate) path: PathBuf,
    pub(crate) vault: LocalVault,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SelectionRecord {
    pub(crate) kind: VaultKind,
    pub(crate) path: PathBuf,
}

impl ManagedVault {
    pub(crate) fn new(data_dir: PathBuf) -> Result<Self, VaultError> {
        let private_dir = private_vault_dir(&data_dir)?;
        let legacy_dir = data_dir.join("vault");
        let mut selection_path = data_dir;
        selection_path.push("vault-selection.json");
        Ok(Self {
            private_dir,
            legacy_dir,
            selection_path,
        })
    }

    pub(crate) fn validate_paths(&self) -> Result<(), VaultError> {
        let data_dir = self.selection_path.parent().ok_or_else(|| {
            VaultError::Corrupt(format!("{} has no app data folder", private_vault_name()))
        })?;
        for path in [
            data_dir,
            &self.private_dir,
            &self.legacy_dir,
            &self.selection_path,
        ] {
            check_path(path)?;
        }
        Ok(())
    }

    pub(crate) fn prepare(&self, shared: &VaultLocation) -> Result<(), VaultError> {
        let mut migration = Migration::begin(&self.legacy_dir, &self.private_dir)?;
        // Read and validate the choice before moving anything. A malformed record is never replaced.
        let record = self.read_record(shared)?;
        if self
            .legacy_dir
            .try_exists()
            .map_err(|e| VaultError::io("find the legacy vault", &self.legacy_dir, e))?
            && !matches!(
                detect(&VaultLocation::explicit(&self.legacy_dir))?,
                Detected::One(LocalVault::Shellx { .. })
            )
        {
            // An unrelated partial private folder cannot block an already chosen shared vault.
            if record
                .as_ref()
                .is_some_and(|r| r.kind != VaultKind::VibeWork)
            {
                return Ok(());
            }
            return Err(VaultError::Corrupt(format!(
                "old {} is incomplete; it was kept",
                private_vault_name()
            )));
        }
        migration.relocate()?;
        let publish = (|| {
            if record
                .as_ref()
                .is_some_and(|r| r.kind == VaultKind::VibeWork && r.path == self.legacy_dir)
            {
                if !migration.relocated() {
                    // Keep an absent legacy selection, just like an absent current one, until a choice succeeds.
                    return Ok(());
                }
                self.relocate_record()
            } else if record.is_none() {
                match self.available(shared) {
                    Ok(found) if found.iter().any(|e| e.kind == VaultKind::VibeWork) => {
                        self.save(shared, VaultKind::VibeWork)
                    }
                    // Unrecognised files must not stop the key service from starting: it then reports
                    // UnknownFiles on every vault request, so the person sees the notice, Open folder and Retry.
                    Ok(_) | Err(VaultError::UnknownFiles) => Ok(()),
                    Err(error) => Err(error),
                }
            } else {
                Ok(())
            }
        })();
        if let Err(error) = publish {
            migration.rollback()?;
            return Err(error);
        }
        migration.finish()
    }

    fn relocate_record(&self) -> Result<(), VaultError> {
        let body = serde_json::to_vec_pretty(&SelectionRecord {
            kind: VaultKind::VibeWork,
            path: self.private_dir.clone(),
        })
        .map_err(|e| VaultError::Corrupt(e.to_string()))?;
        let tmp = self.selection_path.with_file_name(format!(
            ".vault-relocation-{}.tmp",
            hex::encode(vault_core::random_bytes::<8>())
        ));
        write_synced(&tmp, &body)?;
        let result = std::fs::rename(&tmp, &self.selection_path).map_err(|e| {
            VaultError::io("update relocated vault selection", &self.selection_path, e)
        });
        let _ = std::fs::remove_file(&tmp);
        result
    }

    pub(crate) fn path_for(&self, shared: &VaultLocation, kind: VaultKind) -> PathBuf {
        match kind {
            VaultKind::VibeWork => self.private_dir.clone(),
            VaultKind::Shellx | VaultKind::Desktop => shared.profile_dir.clone(),
        }
    }

    pub(crate) fn selected(&self, shared: &VaultLocation) -> Result<Option<VaultKind>, VaultError> {
        Ok(self.read_record(shared)?.map(|record| record.kind))
    }

    /// A saved choice remains on disk while its folder is absent (including an unplugged drive).
    pub(crate) fn selected_missing(&self, shared: &VaultLocation) -> Result<bool, VaultError> {
        let Some(record) = self.read_record(shared)? else {
            return Ok(false);
        };
        match std::fs::symlink_metadata(&record.path) {
            Ok(_) => Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(VaultError::io(
                "find selected vault folder",
                &record.path,
                error,
            )),
        }
    }

    /// Only a present choice binds an explicit create/unlock action; this never changes the record.
    pub(crate) fn present_selection(
        &self,
        shared: &VaultLocation,
    ) -> Result<Option<VaultKind>, VaultError> {
        if self.selected_missing(shared)? {
            Ok(None)
        } else {
            self.selected(shared)
        }
    }

    pub(crate) fn read_record(
        &self,
        shared: &VaultLocation,
    ) -> Result<Option<SelectionRecord>, VaultError> {
        let raw = match std::fs::read(&self.selection_path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(VaultError::io(
                    "read vault selection",
                    &self.selection_path,
                    error,
                ));
            }
        };
        let record: SelectionRecord = serde_json::from_slice(&raw)
            .map_err(|_| VaultError::Corrupt("vault selection is invalid".to_owned()))?;
        if record.path != self.path_for(shared, record.kind)
            && !(record.kind == VaultKind::VibeWork && record.path == self.legacy_dir)
        {
            return Err(VaultError::Corrupt(
                "vault selection location changed".to_owned(),
            ));
        }
        Ok(Some(record))
    }

    pub(crate) fn save(&self, shared: &VaultLocation, kind: VaultKind) -> Result<(), VaultError> {
        self.save_inner(shared, kind, false)
    }

    /// Commits an explicit successful choice, replacing an absent selection only at this point.
    pub(crate) fn save_choice(
        &self,
        shared: &VaultLocation,
        kind: VaultKind,
    ) -> Result<(), VaultError> {
        self.save_inner(shared, kind, true)
    }

    fn save_inner(
        &self,
        shared: &VaultLocation,
        kind: VaultKind,
        replace_missing: bool,
    ) -> Result<(), VaultError> {
        let path = self.path_for(shared, kind);
        let body = serde_json::to_vec_pretty(&SelectionRecord { kind, path })
            .map_err(|error| VaultError::Corrupt(error.to_string()))?;
        let dir = self.selection_path.parent().ok_or_else(|| {
            VaultError::Corrupt("vault selection has no parent folder".to_owned())
        })?;
        create_private_dir_all(dir)?;
        let lock_path = dir.join(".vault-selection.lock");
        check_path(&lock_path)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| VaultError::io("open selection lock", &lock_path, e))?;
        lock.lock()
            .map_err(|e| VaultError::io("lock vault selection", &lock_path, e))?;
        let tmp = dir.join(format!(
            ".vault-selection-{}.tmp",
            hex::encode(vault_core::random_bytes::<8>())
        ));
        write_synced(&tmp, &body)?;
        if replace_missing && self.selected_missing(shared)? {
            let result = std::fs::rename(&tmp, &self.selection_path)
                .map_err(|e| VaultError::io("save vault selection", &self.selection_path, e));
            let _ = std::fs::remove_file(&tmp);
            return result;
        }
        // Create once: two app processes choosing different vaults cannot replace each other's
        // record. A concurrent identical choice is harmless; a different choice is refused.
        let publish = std::fs::hard_link(&tmp, &self.selection_path);
        let _ = std::fs::remove_file(&tmp);
        match publish {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if self.selected(shared)? == Some(kind) {
                    Ok(())
                } else {
                    Err(VaultError::SelectionMismatch)
                }
            }
            Err(error) => Err(VaultError::io(
                "save vault selection",
                &self.selection_path,
                error,
            )),
        }
    }

    pub(crate) fn available(
        &self,
        shared: &VaultLocation,
    ) -> Result<Vec<AvailableVault>, VaultError> {
        let mut found = Vec::new();
        let private = VaultLocation::explicit(&self.private_dir);
        let private_detection = detect(&private);
        let selected_shared = matches!(
            self.selected(shared)?,
            Some(VaultKind::Shellx | VaultKind::Desktop)
        );
        // An already selected shared vault must keep working when an unrelated private folder is
        // damaged. Before selection, damaged private data blocks creation over that folder.
        if !selected_shared
            || matches!(
                &private_detection,
                Ok(Detected::One(LocalVault::Shellx { .. }))
            )
        {
            match private_detection? {
                Detected::One(vault @ LocalVault::Shellx { .. }) => found.push(AvailableVault {
                    kind: VaultKind::VibeWork,
                    path: self.private_dir.clone(),
                    vault,
                }),
                Detected::None if being_created(&self.private_dir) => {}
                Detected::None => {
                    // A prior creation may have written encrypted repository data before its profile.
                    // Treat that as damaged, never initialize another keyfile over the same folder.
                    match std::fs::read_dir(&self.private_dir) {
                        Ok(entries) => {
                            if holds_vault_data(entries) {
                                return Err(VaultError::UnknownFiles);
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => {
                            return Err(VaultError::io(
                                "inspect private vault folder",
                                &self.private_dir,
                                error,
                            ));
                        }
                    }
                }
                _ => {
                    return Err(VaultError::Corrupt(format!(
                        "{} folder has an unsupported layout",
                        private_vault_name()
                    )));
                }
            }
        }
        // The app-owned vault is independent of the shared profile. A damaged or inaccessible
        // shared profile is not a reason to prevent creation or unlock of the private one.
        match detect(shared).unwrap_or(Detected::None) {
            Detected::One(vault @ LocalVault::Shellx { .. }) => found.push(AvailableVault {
                kind: VaultKind::Shellx,
                path: shared.profile_dir.clone(),
                vault,
            }),
            Detected::One(vault @ LocalVault::Desktop { .. }) => found.push(AvailableVault {
                kind: VaultKind::Desktop,
                path: shared.profile_dir.clone(),
                vault,
            }),
            Detected::Two { shellx, desktop } => {
                found.push(AvailableVault {
                    kind: VaultKind::Shellx,
                    path: shared.profile_dir.clone(),
                    vault: shellx,
                });
                found.push(AvailableVault {
                    kind: VaultKind::Desktop,
                    path: shared.profile_dir.clone(),
                    vault: desktop,
                });
            }
            Detected::None
            | Detected::LegacyOnly
            | Detected::SetupUnfinished
            | Detected::Remote => {}
        }
        Ok(found)
    }

    pub(crate) fn has_record(&self) -> bool {
        Path::new(&self.selection_path).is_file()
    }
}

#[cfg(test)]
mod creating_tests {
    use super::*;

    #[test]
    fn a_private_folder_being_created_is_not_reported_as_damaged() {
        let root = std::env::temp_dir().join(format!("vw-vault-creating-{}", std::process::id()));
        let data = root.join("app").join("data");
        std::fs::create_dir_all(&data).unwrap();
        let managed = ManagedVault::new(data).unwrap();
        // What an interrupted (or still running) creation leaves: repository data, no profile yet.
        std::fs::create_dir_all(managed.private_dir.join("repo")).unwrap();
        std::fs::write(managed.private_dir.join("repo").join("keyfile"), b"{}").unwrap();
        let shared = VaultLocation::explicit(root.join("shared"));
        assert!(matches!(
            managed.available(&shared),
            Err(VaultError::UnknownFiles)
        ));

        let creating = Creating::begin(&managed.private_dir).unwrap();
        assert!(
            Creating::begin(&managed.private_dir).is_none(),
            "a second creation of the same folder must not start"
        );
        let available = managed.available(&shared).unwrap();
        assert!(
            available
                .iter()
                .all(|vault| vault.kind != VaultKind::VibeWork)
        );

        drop(creating);
        assert!(
            matches!(managed.available(&shared), Err(VaultError::UnknownFiles)),
            "after the creation ends, leftover data without a profile is damaged again"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    fn managed_in(root: &Path) -> ManagedVault {
        let data = root.join("app").join("data");
        std::fs::create_dir_all(&data).unwrap();
        let managed = ManagedVault::new(data).unwrap();
        std::fs::create_dir_all(&managed.private_dir).unwrap();
        managed
    }

    fn fresh_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("vw-vault-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        root
    }

    #[test]
    fn ordinary_system_metadata_never_blocks_startup() {
        let root = fresh_root("meta");
        let managed = managed_in(&root);
        for name in [".DS_Store", "Thumbs.db", "desktop.ini", "._profile.json"] {
            std::fs::write(managed.private_dir.join(name), b"x").unwrap();
        }
        let shared = VaultLocation::explicit(root.join("shared"));
        assert!(managed.available(&shared).is_ok());
        // The files are not ours and are left alone.
        assert!(managed.private_dir.join(".DS_Store").is_file());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_temp_looking_file_is_never_deleted_and_blocks() {
        let root = fresh_root("tmp");
        let managed = managed_in(&root);
        let tmp = managed.private_dir.join(".tmp-0123456789abcdef");
        std::fs::write(&tmp, b"could be the only copy").unwrap();
        let shared = VaultLocation::explicit(root.join("shared"));
        assert!(matches!(
            managed.available(&shared),
            Err(VaultError::UnknownFiles)
        ));
        assert_eq!(std::fs::read(&tmp).unwrap(), b"could be the only copy");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_folder_named_like_metadata_is_unknown() {
        let root = fresh_root("metadir");
        let managed = managed_in(&root);
        std::fs::create_dir_all(managed.private_dir.join(".DS_Store")).unwrap();
        let shared = VaultLocation::explicit(root.join("shared"));
        assert!(matches!(
            managed.available(&shared),
            Err(VaultError::UnknownFiles)
        ));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_fresh_folder_with_an_unknown_file_still_prepares() {
        let root = fresh_root("fresh");
        let managed = managed_in(&root);
        std::fs::write(managed.private_dir.join("notes.txt"), b"mine").unwrap();
        let shared = VaultLocation::explicit(root.join("shared"));
        assert!(managed.prepare(&shared).is_ok());
        assert!(!managed.has_record(), "nothing is selected or written");
        assert!(matches!(
            managed.available(&shared),
            Err(VaultError::UnknownFiles)
        ));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_unknown_file_stays_untouched_and_still_blocks() {
        let root = fresh_root("unknown");
        let managed = managed_in(&root);
        let unknown = managed.private_dir.join("notes.txt");
        let lookalike = managed.private_dir.join(".tmp-notahexname");
        std::fs::write(&unknown, b"mine").unwrap();
        std::fs::write(&lookalike, b"mine too").unwrap();
        std::fs::write(managed.private_dir.join(".DS_Store"), b"x").unwrap();
        let shared = VaultLocation::explicit(root.join("shared"));
        assert!(matches!(
            managed.available(&shared),
            Err(VaultError::UnknownFiles)
        ));
        assert_eq!(std::fs::read(&unknown).unwrap(), b"mine");
        assert_eq!(std::fs::read(&lookalike).unwrap(), b"mine too");
        std::fs::remove_dir_all(&root).ok();
    }
}
