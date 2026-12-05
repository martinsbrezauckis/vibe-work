//! The Windows desktop owns and authenticates each Cut tool process. The Vibe adapter can only attach.

use serde::{Deserialize, Serialize};

/// Desktop-only actions for the separate first-party connection.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CutConnectorAction {
    /// Reads the current status without starting anything.
    State,
    /// Starts or reconnects the app-owned Cut tools after a fresh signature and role check.
    Add,
    /// Turns off the app-owned Cut tools.
    Off,
}

/// The Windows app-owned Cut connection as shown in the desktop card.
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum CutConnectorReply {
    /// This desktop does not have a verified connector route.
    Unavailable,
    /// The verified connector has not been added.
    Available,
    /// ShellX Cut was added and its tool server answered the MCP handshake and tool inventory.
    Connected,
    /// The saved Cut choice is off.
    Off,
    /// The person closed the native confirmation without choosing to connect.
    Declined,
    /// The tools are detached and a stopped process has not been confirmed yet.
    StopPending {
        /// Why the person can retry Turn off.
        reason: String,
    },
    /// A signed installation could not be verified or started.
    Refused {
        /// The reason the card can display alongside the ordinary Developer route.
        reason: String,
    },
}

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
#[path = "cut_connector_wire_message.rs"]
mod wire_message;

#[cfg(all(windows, target_arch = "x86_64"))]
#[path = "cut_connector_windows.rs"]
mod windows;
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) use windows::{CutConnector, cut_name};

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
const CHOICE_FILE: &str = "cut-connector.json";
#[cfg(any(test, all(windows, target_arch = "x86_64")))]
const CHOICE_LIMIT: u64 = 16;

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
fn saved_choice(data: &std::path::Path) -> std::io::Result<Option<bool>> {
    use std::{io, path::Path};
    match vw_platform::private_read::bounded(data, Path::new(CHOICE_FILE), CHOICE_LIMIT) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
fn may_restore(epoch: u64, saved: Option<bool>) -> bool {
    epoch == 0 && saved == Some(true)
}

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
fn complete_stop<T>(owned: &mut Option<T>, exited: bool) -> bool {
    if exited {
        owned.take();
    }
    owned.is_none()
}

#[cfg(test)]
mod boundary_tests {
    use super::*;

    #[tokio::test]
    async fn queued_restore_cannot_undo_a_later_off() {
        use std::sync::Arc;
        let epoch = Arc::new(tokio::sync::Mutex::new(0));
        let mut off = epoch.lock().await;
        let queued = {
            let epoch = epoch.clone();
            tokio::spawn(async move { may_restore(*epoch.lock().await, Some(true)) })
        };
        *off += 1;
        drop(off);
        assert!(!queued.await.expect("queued restore result"));
        assert!(!may_restore(0, Some(false)));
        assert!(may_restore(0, Some(true)));
    }

    #[test]
    fn a_stop_without_a_confirmed_exit_retains_the_owned_handle() {
        let mut owned = Some(42);
        assert!(!complete_stop(&mut owned, false));
        assert_eq!(owned, Some(42));
        assert!(complete_stop(&mut owned, true));
        assert_eq!(owned, None);
    }

    #[cfg(unix)]
    #[test]
    fn saved_cut_choice_refuses_a_symbolic_link() {
        let directory = tempfile::tempdir().expect("disposable app data");
        let source = directory.path().join("other.json");
        std::fs::write(&source, b"true\n").expect("fixture bytes");
        std::os::unix::fs::symlink(&source, directory.path().join(CHOICE_FILE))
            .expect("linked choice fixture");
        assert!(saved_choice(directory.path()).is_err());
    }

    #[test]
    fn saved_cut_choice_rejects_trailing_truncated_json() {
        let directory = tempfile::tempdir().expect("disposable app data");
        std::fs::write(directory.path().join(CHOICE_FILE), b"true            [")
            .expect("choice with incomplete trailing JSON");
        assert!(saved_choice(directory.path()).is_err());
    }

    #[test]
    fn saved_cut_choice_rejects_oversized_whitespace() {
        let directory = tempfile::tempdir().expect("disposable app data");
        std::fs::write(
            directory.path().join(CHOICE_FILE),
            b"true                     ",
        )
        .expect("oversized choice fixture");
        assert!(saved_choice(directory.path()).is_err());
    }

    #[test]
    fn saved_cut_choice_reads_the_complete_boolean_and_allows_an_absent_file() {
        let directory = tempfile::tempdir().expect("disposable app data");
        assert_eq!(
            saved_choice(directory.path()).expect("missing choice"),
            None
        );
        for (contents, expected) in [("true\n", true), ("false\n", false)] {
            std::fs::write(directory.path().join(CHOICE_FILE), contents).expect("valid choice");
            assert_eq!(
                saved_choice(directory.path()).expect("valid choice"),
                Some(expected)
            );
        }
    }
}
