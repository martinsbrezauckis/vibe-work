//! Host startup switches and ordinary UI preferences, persisted as `settings.json` in the
//! app's data directory. Today: the Debug API switch (on in development builds, off in
//! user builds unless the user turns it on in Settings), the per-session terminal cap, and two
//! user-build switches: sharing the Vibe CLI's sessions and downloading updates by itself, and whether the question
//! about the right-click menus was answered.
//!
//! Depends on: serde and the core's atomic settings writer. Called by: [`crate::Host`] for startup
//! switches and the desktop preference command for the UI allowlist, independent of browser profiles.
//! Invariants:
//! - A missing, unreadable or corrupt file means "defaults" and is logged; it never stops the app.
//! - Writes go to a temporary file in the same folder and are renamed into place, so a crash
//!   leaves the old file or the new one, never half of one.
//! - The file holds no secret.

use std::path::Path;

use serde::{Deserialize, Serialize};
use tracing::warn;

#[path = "session_scope.rs"]
pub(crate) mod session_scope;

/// Persisted host settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostSettings {
    /// The user's Debug API switch; `None` when never set (the build default applies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_api: Option<bool>,
    /// Most terminals one session may have open; `None` keeps the default (4). Applied at
    /// start, clamped to 1..=16. No Settings control yet: the file is the setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminals_per_session: Option<u16>,
    /// User builds: list and save sessions in the Vibe CLI's session
    /// folder so the app and the CLI see the same history. Older profiles store this in settings.json.
    /// Loading resolves the retained selection first and recovers a saved managed home when no choice exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_cli_sessions: Option<bool>,
    /// User builds that carry an update endpoint: download a newer version in the background
    /// as soon as it is found (`None` = on). Off = ask before downloading. Checks and the notification happen
    /// either way, and nothing is ever installed without the user's agreement. A build without an endpoint never
    /// checks, whatever this says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_download: Option<bool>,
    /// macOS and Linux: the one-time question about the right-click menus ("Send to Vibe Work") was answered,
    /// or the switch was used. `None` = not yet (the setup or start screen asks once).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_to_asked: Option<bool>,
}

/// The highest per-session terminal cap the setting may ask for.
pub const MAX_TERMINALS_PER_SESSION: u16 = 16;

impl HostSettings {
    /// The terminal cap to use: the setting clamped to 1..=[`MAX_TERMINALS_PER_SESSION`], if set.
    #[must_use]
    pub fn terminal_cap(&self) -> Option<usize> {
        self.terminals_per_session
            .map(|n| usize::from(n.clamp(1, MAX_TERMINALS_PER_SESSION)))
    }

    /// Whether to share the Vibe CLI's session folder. An unspecified choice defaults to on.
    #[must_use]
    pub fn share_cli_sessions(&self) -> bool {
        self.share_cli_sessions.unwrap_or(true)
    }

    /// Whether a found update is downloaded in the background (default on).
    #[must_use]
    pub fn auto_download(&self) -> bool {
        self.auto_download.unwrap_or(true)
    }
}

impl HostSettings {
    /// Reads `path` and resolves chat sharing from the retained data alongside it.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let mut settings = match vw_core_api::read_app_settings(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                warn!(path = %path.display(), %error, "settings file is not valid; using defaults");
                Self::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                warn!(path = %path.display(), %error, "settings file unreadable; using defaults");
                Self::default()
            }
        };
        if let Some(data) = path.parent() {
            settings.share_cli_sessions = session_scope::retained(data)
                .or(settings.share_cli_sessions)
                .or_else(|| session_scope::has_saved_chat(data).then_some(false));
        }
        settings
    }

    /// Writes the settings atomically (temp file, then rename), creating the folder if needed.
    ///
    /// # Errors
    /// The I/O error when the folder or file cannot be written.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let fields = serde_json::to_value(self).map_err(std::io::Error::other)?;
        let serde_json::Value::Object(mut fields) = fields else {
            return Err(std::io::Error::other("app settings must be an object"));
        };
        for key in [
            "debugApi",
            "terminalsPerSession",
            "shareCliSessions",
            "autoDownload",
            "sendToAsked",
        ] {
            fields.entry(key).or_insert(serde_json::Value::Null);
        }
        // Ordinary preference writes must not copy the retained selection into settings.json.
        if path.parent().and_then(session_scope::retained).is_some() {
            fields.remove("shareCliSessions");
        }
        vw_core_api::write_app_settings(path, fields)
    }
}

/// Ordinary UI preferences stored outside browser profiles so sensitive cleanup can remove those profiles.
/// Only these keys may survive; drafts, session identities, sign-ins and vault state never enter this record.
pub const UI_PREFERENCE_KEYS: &[&str] = &[
    "vw.theme",
    "vw.panelWidths",
    "vw.statusUsage",
    "vw.openFilesIn",
    "vw.showThinkingExpanded",
    "vw.markVibeLines",
    "vw.saveBeforeSend",
    "vw.openHtmlMarkdownAs",
    "vw.accessibility",
    "vw.notifyLevel",
    "vw.voice",
    "vw.defaultReasoning",
    "vw.errorDetail",
];

/// Reads or replaces the ordinary UI preference record through the existing atomic settings writer.
///
/// # Errors
/// Refuses unknown keys, oversized values, damaged settings, and I/O failures without rewriting the file.
pub fn ui_preferences(
    path: &Path,
    update: Option<std::collections::BTreeMap<String, String>>,
) -> std::io::Result<std::collections::BTreeMap<String, String>> {
    if let Some(update) = update {
        if update
            .iter()
            .any(|(key, value)| !UI_PREFERENCE_KEYS.contains(&key.as_str()) || value.len() > 16_384)
        {
            return Err(std::io::Error::other("Invalid UI preference"));
        }
        let mut fields = serde_json::Map::new();
        fields.insert(
            "uiPreferences".into(),
            serde_json::to_value(&update).map_err(std::io::Error::other)?,
        );
        vw_core_api::write_app_settings(path, fields)?;
        return Ok(update);
    }
    let settings: serde_json::Value = match vw_core_api::read_app_settings(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(std::io::Error::other)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(std::collections::BTreeMap::new());
        }
        Err(error) => return Err(error),
    };
    Ok(settings
        .get("uiPreferences")
        .and_then(serde_json::Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| {
            let value = value.as_str()?;
            (UI_PREFERENCE_KEYS.contains(&key.as_str()) && value.len() <= 16_384)
                .then(|| (key.clone(), value.to_owned()))
        })
        .collect())
}

#[cfg(test)]
#[path = "settings_scope_tests.rs"]
mod session_scope_tests;

#[cfg(test)]
mod ui_preference_tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn ordinary_preferences_survive_profile_removal_and_host_setting_writes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let profile = root.path().join("EBWebView");
        std::fs::create_dir(&profile).unwrap();
        std::fs::write(profile.join("private-draft"), "synthetic private chat").unwrap();
        let values = BTreeMap::from([("vw.saveBeforeSend".into(), "off".into())]);
        ui_preferences(&path, Some(values.clone())).unwrap();
        HostSettings {
            share_cli_sessions: Some(false),
            ..HostSettings::default()
        }
        .save(&path)
        .unwrap();
        std::fs::remove_dir_all(&profile).unwrap();
        assert_eq!(ui_preferences(&path, None).unwrap(), values);
        assert!(!HostSettings::load(&path).share_cli_sessions());
        // The ordinary-data choice removes settings.json too.
        std::fs::remove_file(&path).unwrap();
        assert!(ui_preferences(&path, None).unwrap().is_empty());
    }

    #[test]
    fn unknown_keys_and_large_values_cannot_enter_the_retained_record() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        std::fs::write(&path, br#"{"autoDownload":false}"#).unwrap();
        let before = std::fs::read(&path).unwrap();
        for values in [
            BTreeMap::from([("vw.composerDrafts".into(), "private".into())]),
            BTreeMap::from([("vw.saveBeforeSend".into(), "x".repeat(16_385))]),
        ] {
            assert!(ui_preferences(&path, Some(values)).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        std::fs::write(
            &path,
            br#"{"uiPreferences":{"vw.saveBeforeSend":"off","vw.composerDrafts":"private"}}"#,
        )
        .unwrap();
        assert_eq!(
            ui_preferences(&path, None).unwrap(),
            BTreeMap::from([("vw.saveBeforeSend".into(), "off".into())])
        );
    }

    #[test]
    fn damaged_settings_are_reported_without_replacing_them() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        std::fs::write(&path, "{broken").unwrap();
        assert!(ui_preferences(&path, None).is_err());
        assert!(ui_preferences(&path, Some(BTreeMap::new())).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{broken");
    }
}

#[cfg(test)]
mod private_settings_read_tests {
    use super::*;

    const VALID_SETTINGS: &str =
        r#"{"shareCliSessions":false,"uiPreferences":{"vw.saveBeforeSend":"off"}}"#;

    #[test]
    fn oversized_settings_fall_back_and_preferences_refuse_them() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        std::fs::write(&path, VALID_SETTINGS).unwrap();
        assert!(!HostSettings::load(&path).share_cli_sessions());
        assert_eq!(
            ui_preferences(&path, None)
                .unwrap()
                .get("vw.saveBeforeSend")
                .map(String::as_str),
            Some("off")
        );
        let mut contents = VALID_SETTINGS.to_owned();
        contents.push_str(&" ".repeat(2 * 1024 * 1024));
        std::fs::write(&path, contents).unwrap();

        assert!(HostSettings::load(&path).share_cli_sessions());
        assert!(ui_preferences(&path, None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn linked_settings_fall_back_and_preferences_refuse_them() {
        let root = tempfile::tempdir().unwrap();
        let original = root.path().join("original.json");
        let path = root.path().join("settings.json");
        std::fs::write(&original, VALID_SETTINGS).unwrap();
        std::os::unix::fs::symlink(&original, &path).unwrap();

        assert!(HostSettings::load(&path).share_cli_sessions());
        assert!(ui_preferences(&path, None).is_err());
    }
}
