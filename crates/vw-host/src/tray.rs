//! Window-close decisions and installation preferences. Depends on the shared settings writer;
//! the desktop wiring calls it before hiding. Explicit exit and restart always proceed.
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};

/// Whether a native request may hide the main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    /// The window's Close action.
    Close,
    /// Quit, session end, or an update restart.
    Exit,
}

/// True only for a close with both the preference and a reachable tray.
#[must_use]
pub fn hides(action: WindowAction, enabled: bool, icon: bool, host: bool) -> bool {
    action == WindowAction::Close && enabled && icon && host
}

/// A hidden window must come back when its tray host is lost.
#[must_use]
pub fn must_reveal(visible: bool, host: bool) -> bool {
    !visible && !host
}

/// The General switch and whether this run offers it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayView {
    /// Close keeps the application running (default on).
    pub enabled: bool,
    /// This run has an icon and a reachable host.
    pub available: bool,
}

/// Preferences saved independently of host startup settings, preserving every unrelated field.
pub struct TrayPreferences {
    path: PathBuf,
    enabled: bool,
    noticed: bool,
}

impl TrayPreferences {
    /// Missing settings keep close-to-tray on and the notice unseen.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let value = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .unwrap_or(Value::Null);
        Self {
            path: path.to_owned(),
            enabled: value
                .get("closeToTray")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            noticed: value
                .get("trayNoticeShown")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }

    /// The confirmed switch.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Save before applying; failed writes keep the confirmed value.
    /// # Errors
    /// The settings writer's I/O error.
    pub fn set_enabled(&mut self, enabled: bool) -> std::io::Result<()> {
        self.write("closeToTray", enabled)?;
        self.enabled = enabled;
        Ok(())
    }

    /// Claims the first actual hide, once per installation, even if notifications are disabled
    /// or the OS refuses. Save before handing the notice to the OS, so a restart never repeats it.
    /// # Errors
    /// The settings writer's I/O error; no notice may be shown then.
    pub fn first_hide(&mut self) -> std::io::Result<bool> {
        if self.noticed {
            return Ok(false);
        }
        self.write("trayNoticeShown", true)?;
        self.noticed = true;
        Ok(true)
    }

    fn write(&self, key: &str, value: bool) -> std::io::Result<()> {
        let mut fields = serde_json::Map::new();
        fields.insert(key.to_owned(), json!(value));
        vw_core_api::write_app_settings(&self.path, fields)
    }
}

/// The longest chat name the tray tooltip and its menu items show, in characters (kept compact).
pub const TRAY_CHAT_MAX: usize = 24;

/// A chat name as the tray shows it: at most [`TRAY_CHAT_MAX`] characters, ending in an ellipsis when cut. Line
/// breaks and other control characters become spaces so a name never breaks the tooltip or a menu item.
#[must_use]
pub fn short_chat(name: &str) -> String {
    let flat: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.trim();
    if flat.chars().count() <= TRAY_CHAT_MAX {
        return flat.to_owned();
    }
    let kept: String = flat.chars().take(TRAY_CHAT_MAX - 1).collect();
    format!("{}…", kept.trim_end())
}

/// The tray tooltip while chats use the built-in browser: `Vibe Work: <chat> uses the browser` for one chat, and
/// `Vibe Work: <n> chats use the browser` for several. `None` when no chat does (the tooltip is the plain name).
#[must_use]
pub fn browser_tooltip(chats: &[&str]) -> Option<String> {
    match chats {
        [] => None,
        [one] => Some(format!("Vibe Work: {} uses the browser", short_chat(one))),
        many => Some(format!("Vibe Work: {} chats use the browser", many.len())),
    }
}

/// The tray menu's item that pauses browser access (every listed chat).
pub const PAUSE_BROWSER: &str = "Pause browser access";

/// The tray menu's item that stops one chat.
#[must_use]
pub fn stop_chat_label(chat: &str) -> String {
    format!("Stop {}", short_chat(chat))
}

#[cfg(test)]
mod browser_use_tests {
    use super::*;

    #[test]
    fn a_long_chat_name_is_cut_to_24_characters_with_an_ellipsis() {
        let name = "Plan the quarterly budget review with finance";
        let short = short_chat(name);
        assert_eq!(short.chars().count(), TRAY_CHAT_MAX);
        assert!(short.ends_with('…'), "{short}");
        assert_eq!(short_chat("Short name"), "Short name");
        let exact = "a".repeat(TRAY_CHAT_MAX);
        assert_eq!(short_chat(&exact), exact);
    }

    #[test]
    fn a_name_is_cut_by_characters_never_inside_one() {
        let name = "é".repeat(40);
        let short = short_chat(&name);
        assert_eq!(short.chars().count(), TRAY_CHAT_MAX);
        assert!(short.is_char_boundary(short.len()));
    }

    #[test]
    fn line_breaks_in_a_name_never_reach_the_tooltip_or_menu() {
        assert_eq!(short_chat("one\ntwo\r\nthree"), "one two  three");
        assert_eq!(stop_chat_label("a\nb"), "Stop a b");
    }

    #[test]
    fn the_tooltip_names_one_chat_and_counts_several() {
        assert_eq!(browser_tooltip(&[]), None);
        assert_eq!(
            browser_tooltip(&["Taxes"]).as_deref(),
            Some("Vibe Work: Taxes uses the browser")
        );
        assert_eq!(
            browser_tooltip(&["Taxes", "Plan"]).as_deref(),
            Some("Vibe Work: 2 chats use the browser")
        );
        let long = "x".repeat(60);
        let tip = browser_tooltip(&[long.as_str()]).unwrap();
        assert!(tip.chars().count() < 60, "{tip}");
    }

    #[test]
    fn the_menu_words_are_the_decided_ones() {
        assert_eq!(PAUSE_BROWSER, "Pause browser access");
        assert_eq!(stop_chat_label("Taxes"), "Stop Taxes");
    }
}
