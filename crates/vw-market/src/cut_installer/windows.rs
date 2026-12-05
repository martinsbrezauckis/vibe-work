//! Finishes download, binds the downloaded bytes to `WinTrust`, and holds them through native confirmation.

use super::{
    ORIGIN, download_client, installer_version_supported, redirect_target, response, stream,
};
use reqwest::Url;
use sha2::{Digest, Sha256};
#[cfg(feature = "cut-trust-probe")]
use std::io::Read;
use std::{
    io::{self, Seek, SeekFrom},
    path::Path,
    process::{Child, ExitStatus},
    time::Duration,
};
use vw_platform::{
    confirm_window::{ConfirmSpec, show},
    cut_trust::{CutImage, CutStage, Purpose},
};

const INSTALLER_LIMIT: u64 = 128 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

/// The exact verified installer awaiting a separate native window confirmation.
pub struct PendingInstaller {
    image: CutImage,
    stage: CutStage,
    version: String,
}

/// A process the person started, owning the staged file until it exits.
pub struct RunningInstaller {
    child: Child,
    _stage: CutStage,
}

impl RunningInstaller {
    /// Waits for the interactive installer to finish and releases its staged file.
    /// # Errors
    /// The OS could not wait for this child.
    pub fn wait(mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }
}

impl PendingInstaller {
    /// The numeric version obtained from the held signed file.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Opens a native confirmation owned by the desktop window. Only its Start button launches the image.
    /// The desktop caller is responsible for admitting a real window action and excluding Debug API callers.
    /// # Errors
    /// Returns an error if the confirmation or unelevated process creation cannot be completed.
    pub async fn confirm_and_start(
        self,
        parent: isize,
    ) -> Result<Option<RunningInstaller>, String> {
        self.confirm_and_start_if(parent, || true).await
    }

    /// Asks in the native window, then rechecks the desktop's current consent boundary before starting.
    /// # Errors
    /// The window was replaced or driven by automation, or setup could not start.
    pub async fn confirm_and_start_if(
        self,
        parent: isize,
        admitted: impl Fn() -> bool,
    ) -> Result<Option<RunningInstaller>, String> {
        if !admitted() {
            return Err("Start the installer from the Vibe Work window.".to_owned());
        }
        let (send, receive) = tokio::sync::oneshot::channel();
        let spec = ConfirmSpec {
            title: "ShellX Cut".to_owned(),
            heading: "Start the ShellX Cut installer?".to_owned(),
            body: format!("Version {}\nPublisher U1C", self.version),
            buttons: vec!["Cancel".to_owned(), "Start installer".to_owned()],
        };
        let dialog = show(
            parent,
            &spec,
            Box::new(move |answer| {
                let _ = send.send(answer);
            }),
        )?;
        let answer = tokio::time::timeout(CONFIRM_TIMEOUT, receive).await;
        drop(dialog);
        if !matches!(answer, Ok(Ok(Some(1)))) {
            return Ok(None);
        }
        if !admitted() {
            return Err("Start the installer from the Vibe Work window.".to_owned());
        }
        let child = self.image.start().map_err(|error| error.to_string())?;
        Ok(Some(RunningInstaller {
            child,
            _stage: self.stage,
        }))
    }
}

/// Downloads from the one compiled Cut release location into the app's own protected data root.
/// The result has no automatic start action. Nothing is presented until the complete held file verifies.
/// # Errors
/// Networking, staging, `WinTrust`, version or exact-byte checks fail.
pub async fn prepare_windows_installer(app_data: &Path) -> Result<PendingInstaller, String> {
    tokio::time::timeout(DOWNLOAD_TIMEOUT, prepare(app_data))
        .await
        .map_err(|_| "The ShellX Cut download timed out.".to_owned())?
}

async fn prepare(app_data: &Path) -> Result<PendingInstaller, String> {
    let client = download_client(
        &vw_mistral::network::current(),
        vw_mistral::tls_builder().https_only(true),
    )?;
    let origin = Url::parse(ORIGIN).map_err(|error| error.to_string())?;
    let (answer, release_version) = response(&client, origin, redirect_target).await?;
    stage_response(app_data, answer, release_version).await
}

async fn stage_response(
    app_data: &Path,
    answer: reqwest::Response,
    release_version: Option<[u16; 3]>,
) -> Result<PendingInstaller, String> {
    let (stage, file) = CutStage::new(app_data).map_err(|error| error.to_string())?;
    let mut file = tokio::fs::File::from_std(file);
    let hash = stream(answer, &mut file, INSTALLER_LIMIT).await?;
    file.sync_all().await.map_err(|error| error.to_string())?;
    drop(file);
    tokio::task::spawn_blocking(move || finish(stage, hash, release_version))
        .await
        .map_err(|error| error.to_string())?
}

#[cfg(feature = "cut-trust-probe")]
/// Stages an independently identified published installer for the disconnected native proof.
/// The digest comes from the maintained Cut release receipt. This path is not a desktop download route.
/// # Errors
/// Staging, size, hash, signature or version validation fails.
pub fn prepare_published_fixture(
    app_data: &Path,
    published: &Path,
    hash: [u8; 32],
) -> Result<PendingInstaller, String> {
    let (stage, mut output) = CutStage::new(app_data).map_err(|error| error.to_string())?;
    let input = std::fs::File::open(published).map_err(|error| error.to_string())?;
    let bytes = io::copy(&mut input.take(INSTALLER_LIMIT + 1), &mut output)
        .map_err(|error| error.to_string())?;
    if !(1..=INSTALLER_LIMIT).contains(&bytes) {
        return Err("The ShellX Cut fixture has an invalid size.".to_owned());
    }
    output.sync_all().map_err(|error| error.to_string())?;
    drop(output);
    finish(stage, hash, None)
}

fn finish(
    stage: CutStage,
    hash: [u8; 32],
    release_version: Option<[u16; 3]>,
) -> Result<PendingInstaller, String> {
    let image =
        CutImage::verify(stage.path(), Purpose::Installer).map_err(|error| error.to_string())?;
    let mut actual = Sha256::new();
    let mut file = image.file();
    file.seek(SeekFrom::Start(0))
        .map_err(|error| error.to_string())?;
    io::copy(&mut file, &mut actual).map_err(|error| error.to_string())?;
    let actual: [u8; 32] = actual.finalize().into();
    if hash != actual {
        return Err("The ShellX Cut download changed before it could be verified.".to_owned());
    }
    let [major, minor, patch, revision] = image.version();
    if !installer_version_supported([major, minor, patch], release_version) {
        return Err(
            "The ShellX Cut installer version is unsupported or does not match the release."
                .to_owned(),
        );
    }
    let version = if revision == 0 {
        format!("{major}.{minor}.{patch}")
    } else {
        format!("{major}.{minor}.{patch}.{revision}")
    };
    Ok(PendingInstaller {
        image,
        stage,
        version,
    })
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
