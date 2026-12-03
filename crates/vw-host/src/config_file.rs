//! Show the app's own config file in the system file manager, never in a file handler.
//! The window supplies no path. The core checks the file and rechecks its identity immediately before dispatch.
//! Depends on vw-core-api and vw-platform; called by the window command in app.

use vw_core_api::{CoreError, ErrorCode};
use vw_platform::OpenFileError;

use crate::host::Host;

/// How the config file was brought to the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ConfigFileOpened {
    /// The file manager was asked to show the file or its containing folder.
    Shown,
}

impl Host {
    /// Shows the app's own config file in the system file manager, without accepting any path.
    ///
    /// # Errors
    /// The core is unavailable, the checked file has changed, or the file manager could not be started.
    pub fn open_config_file(&self) -> Result<ConfigFileOpened, CoreError> {
        let checked = self.core_or_unavailable()?.own_config_file()?;
        show_checked(
            || checked.recheck(),
            || vw_platform::reveal_checked_file(checked.reveal_target()),
        )
    }
}

/// Recheck first and only then dispatch the file manager. The injected callbacks keep tests window-free.
fn show_checked(
    recheck: impl FnOnce() -> Result<(), CoreError>,
    reveal: impl FnOnce() -> Result<(), OpenFileError>,
) -> Result<ConfigFileOpened, CoreError> {
    recheck()?;
    reveal().map_err(|_| {
        CoreError::new(
            ErrorCode::Internal,
            "Vibe Work could not show its config file in its folder. Nothing was changed.",
        )
    })?;
    Ok(ConfigFileOpened::Shown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn repair_action_reveals_without_opening_the_file() {
        let shown = Cell::new(false);
        let answer = show_checked(
            || Ok(()),
            || {
                shown.set(true);
                Ok(())
            },
        );
        assert_eq!(answer.unwrap(), ConfigFileOpened::Shown);
        assert!(shown.get());
    }

    #[test]
    fn a_changed_file_is_refused_before_the_file_manager_runs() {
        let shown = Cell::new(false);
        let answer = show_checked(
            || Err(CoreError::new(ErrorCode::Denied, "changed")),
            || {
                shown.set(true);
                Ok(())
            },
        );
        assert_eq!(answer.unwrap_err().code, ErrorCode::Denied);
        assert!(!shown.get());
    }

    #[test]
    fn file_manager_failure_is_reported() {
        let answer = show_checked(|| Ok(()), || Err(OpenFileError::Spawn("missing".into())));
        let error = answer.unwrap_err();
        assert_eq!(error.code, ErrorCode::Internal);
        assert!(error.message.contains("could not show"));
        assert!(error.message.ends_with("Nothing was changed."));
    }
}
