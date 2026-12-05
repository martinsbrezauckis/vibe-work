//! Bounded reads and atomic writes for the app's settings.json, shared by core features and host switches.
//! Depends on `serde_json` and atomic replacement; preserves unrelated settings and normalizes the scan switch.

use crate::SecretScanSettings;
use serde_json::{Map, Value};
use std::io;
use std::path::Path;
use std::sync::Mutex;
use vw_platform::sync::LockRecover;

static WRITE: Mutex<()> = Mutex::new(());

// Leaves room for the UI preferences and knowledge places even when their JSON strings need escaping.
const MAX_SETTINGS_BYTES: u64 = 2 * 1024 * 1024;

/// Reads the app's settings from one bounded regular-file handle.
/// # Errors
/// The file cannot be opened, is linked or oversized, or could not be read.
pub fn read_app_settings(path: &Path) -> io::Result<Vec<u8>> {
    let root = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    vw_platform::private_read::bounded(root, Path::new(name), MAX_SETTINGS_BYTES)
}

/// Merge app settings and atomically save them. The scan switch is saved without fields older versions wrote.
///
/// # Errors
/// Settings cannot be read, parsed, or written. No Vibe configuration is touched.
pub fn write_app_settings(path: &Path, update: Map<String, Value>) -> std::io::Result<()> {
    let _write = WRITE.lock_or_recover();
    let mut settings = match read_app_settings(path) {
        Ok(bytes) => {
            serde_json::from_slice::<Map<String, Value>>(&bytes).map_err(std::io::Error::other)?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(error) => return Err(error),
    };
    for (key, value) in update {
        if value.is_null() {
            settings.remove(&key);
        } else {
            settings.insert(key, value);
        }
    }
    if let Some(value) = settings.get_mut("secretScan") {
        let scan = saved_scan(value).map_err(std::io::Error::other)?;
        *value = serde_json::to_value(scan).map_err(std::io::Error::other)?;
    }
    let bytes = serde_json::to_vec_pretty(&settings).map_err(io::Error::other)?;
    if bytes.len() as u64 > MAX_SETTINGS_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    vw_platform::atomic_file::replace_file(
        path,
        &bytes,
        vw_platform::atomic_file::MetadataPolicy::NewFile,
    )
}

pub(crate) fn scan_settings(path: &Path) -> SecretScanSettings {
    read_app_settings(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|settings| saved_scan(settings.get("secretScan")?).ok())
        .unwrap_or_default()
}

/// Missing, invalid and older files leave Developer permissions off.
pub(crate) fn developer_permissions_enabled(path: &Path) -> bool {
    read_app_settings(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|settings| {
            settings
                .get("developerPermissions")
                .and_then(Value::as_bool)
        })
        .unwrap_or(false)
}

/// The command-started MCP servers the app paused because Developer permissions is off (`command_pause`). Missing or
/// invalid settings: none.
pub(crate) fn paused_command_servers(path: &Path) -> Vec<String> {
    read_app_settings(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|settings| {
            settings
                .get("pausedCommandMcpServers")?
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
        })
        .unwrap_or_default()
}

/// The saved scan switch. Earlier versions also saved `autoRedact` (automatic redaction, removed): it is dropped and
/// never acts, so such a file keeps its scan setting and other writers can still save. Commands refuse the field.
fn saved_scan(value: &Value) -> serde_json::Result<SecretScanSettings> {
    let mut value = value.clone();
    if let Some(scan) = value.as_object_mut() {
        scan.remove("autoRedact");
    }
    serde_json::from_value(value)
}

/// Missing or older settings keep idle-sleep inhibition on by default.
pub(crate) fn keep_awake_enabled(path: &Path) -> bool {
    read_app_settings(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|settings| settings.get("keepAwake").and_then(Value::as_bool))
        .unwrap_or(true)
}

#[cfg(test)]
mod private_settings_read_tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn oversized_update_leaves_existing_settings_bytes_intact() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let before = br#"{"shareCliSessions":false}"#;
        fs::write(&path, before).unwrap();
        let update = Map::from_iter([("theme".to_owned(), json!("x".repeat(2 * 1024 * 1024)))]);
        let result = write_app_settings(&path, update);

        assert!(result.is_err());
        assert_eq!(fs::read(path).unwrap(), before);
    }

    #[cfg(unix)]
    #[test]
    fn core_reader_and_merge_writer_refuse_linked_settings() {
        let root = tempfile::tempdir().unwrap();
        let original = root.path().join("original.json");
        let path = root.path().join("settings.json");
        let before = br#"{"developerPermissions":true}"#;
        fs::write(&original, before).unwrap();
        std::os::unix::fs::symlink(&original, &path).unwrap();

        assert!(!developer_permissions_enabled(&path));
        assert!(write_app_settings(&path, Map::new()).is_err());
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
        assert_eq!(fs::read(original).unwrap(), before);
    }
}
