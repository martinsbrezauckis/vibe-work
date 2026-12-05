//! The main window's Cut installer offer, bound to its current document and discarded on timeout.

use serde::{Deserialize, Serialize};

/// A desktop-only ShellX Cut installer action.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CutInstallAction {
    /// Checks whether this desktop supports verified download.
    State,
    /// Downloads and verifies a fresh installer offer.
    Download,
    /// Consumes a specific offer behind the native confirmation.
    Start,
    /// Discards the current document’s pending offer.
    Cancel,
}

/// Result displayed in the ShellX Cut connector card.
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum CutInstallReply {
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    /// Verified download is unavailable on this system.
    Unavailable,
    #[cfg(all(windows, target_arch = "x86_64"))]
    /// The verified Windows path is available.
    Available,
    #[cfg(all(windows, target_arch = "x86_64"))]
    /// The signed installer is held and ready for confirmation.
    Ready {
        /// Single-use identifier for this document.
        offer: String,
        /// Version obtained from the held installer.
        version: String,
        /// Publisher verified by Windows.
        publisher: &'static str,
    },
    #[cfg(all(windows, target_arch = "x86_64"))]
    /// The interactive installer exited successfully.
    Finished,
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod windows {
    use super::{CutInstallAction as Action, CutInstallReply as Reply};
    use std::{
        path::Path,
        sync::Arc,
        time::{Duration, Instant},
    };
    use tokio::sync::Mutex;
    use vw_market::cut_installer::{PendingInstaller, prepare_windows_installer};

    const READY_FOR: Duration = Duration::from_secs(300);
    const WINDOW_REQUIRED: &str = "Use the ShellX Cut buttons in the Vibe Work window.";

    struct Offer {
        id: String,
        document: u64,
        expires: Instant,
        installer: PendingInstaller,
    }

    #[derive(Default)]
    pub(crate) struct State {
        operation: Mutex<()>,
        ready: Arc<Mutex<Option<Offer>>>,
    }

    impl State {
        pub(crate) async fn discard_stale(&self, generation: u64) {
            let mut ready = self.ready.lock().await;
            if ready
                .as_ref()
                .is_some_and(|offer| offer.document < generation)
            {
                ready.take();
            }
        }

        pub(crate) async fn execute(
            &self,
            data: &Path,
            document: u64,
            parent: isize,
            admitted: impl Fn() -> bool,
            action: Action,
            offer: Option<&str>,
        ) -> Result<Reply, String> {
            if matches!(action, Action::State) {
                return Ok(Reply::Available);
            }
            if !admitted() {
                return Err(WINDOW_REQUIRED.to_owned());
            }
            if matches!(action, Action::Cancel) {
                let mut ready = self.ready.lock().await;
                if ready
                    .as_ref()
                    .is_some_and(|pending| pending.document == document)
                {
                    ready.take();
                }
                return Ok(Reply::Available);
            }
            let _operation = self
                .operation
                .try_lock()
                .map_err(|_| "A ShellX Cut install is already in progress.".to_owned())?;
            match action {
                Action::Download => {
                    self.ready.lock().await.take();
                    let installer = prepare_windows_installer(data).await?;
                    if !admitted() {
                        return Err(WINDOW_REQUIRED.to_owned());
                    }
                    let version = installer.version().to_owned();
                    let mut nonce = [0; 16];
                    getrandom::fill(&mut nonce).map_err(|error| error.to_string())?;
                    let id = hex::encode(nonce);
                    *self.ready.lock().await = Some(Offer {
                        id: id.clone(),
                        document,
                        expires: Instant::now() + READY_FOR,
                        installer,
                    });
                    let ready = self.ready.clone();
                    let expiry_id = id.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(READY_FOR).await;
                        let mut ready = ready.lock().await;
                        if ready.as_ref().is_some_and(|offer| offer.id == expiry_id) {
                            ready.take();
                        }
                    });
                    Ok(Reply::Ready {
                        offer: id,
                        version,
                        publisher: "U1C",
                    })
                }
                Action::Start => {
                    let installer = {
                        let mut ready = self.ready.lock().await;
                        let matches = ready.as_ref().is_some_and(|pending| {
                            Some(pending.id.as_str()) == offer && pending.document == document
                        });
                        if !matches {
                            return Err(
                                "Download ShellX Cut again before starting setup.".to_owned()
                            );
                        }
                        ready
                            .take()
                            .filter(|pending| pending.expires > Instant::now())
                            .ok_or_else(|| {
                                "Download ShellX Cut again before starting setup.".to_owned()
                            })?
                            .installer
                    };
                    let Some(running) = installer.confirm_and_start_if(parent, admitted).await?
                    else {
                        return Ok(Reply::Available);
                    };
                    let status = tokio::task::spawn_blocking(move || running.wait())
                        .await
                        .map_err(|error| error.to_string())?
                        .map_err(|error| error.to_string())?;
                    if !status.success() {
                        return Err("ShellX Cut setup did not finish. You can try again or open its download page.".to_owned());
                    }
                    Ok(Reply::Finished)
                }
                Action::State | Action::Cancel => Ok(Reply::Available),
            }
        }
    }

    pub(crate) fn recover(data: &Path) {
        let data = data.to_owned();
        tokio::task::spawn_blocking(move || {
            if let Err(error) = vw_platform::cut_trust::CutStage::recover(&data) {
                tracing::debug!(%error, "ShellX Cut stage recovery deferred");
            }
        });
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) use windows::{State, recover};

impl crate::Core {
    /// The privileged Cut card checks this before asking for native input and again before work.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[must_use]
    pub fn admits_shellx_cut_window(&self, current_document: bool) -> bool {
        current_document
            && !crate::command_origin::debug_api_acts(&self.shared, crate::command::Origin::Ui)
    }

    /// Executes the installer card's desktop-only action, outside generic command and Debug dispatch.
    ///
    /// # Errors
    /// The current window is no longer admitted, the offer expired, or Windows could not verify or start setup.
    #[cfg(all(windows, target_arch = "x86_64"))]
    pub async fn shellx_cut_installer(
        &self,
        document: u64,
        parent: isize,
        current_document: impl Fn() -> bool,
        action: CutInstallAction,
        offer: Option<&str>,
    ) -> Result<CutInstallReply, String> {
        let data = self
            .shared
            .developer_permissions
            .settings_path()
            .and_then(std::path::Path::parent)
            .ok_or_else(|| "ShellX Cut needs the app's data folder.".to_owned())?;
        let admitted = || self.admits_shellx_cut_window(current_document());
        self.shared
            .cut_install
            .execute(data, document, parent, admitted, action, offer)
            .await
    }
}
