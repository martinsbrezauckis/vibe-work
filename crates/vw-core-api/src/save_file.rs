//! Writes a file the user chose in a save dialog (or the Debug API named, acting as the user): "Share a page as one
//! file" and "Export as Markdown".
//!
//! Depends on: `pages` (`blocking`), `error`. Called by: `pages_share`, `session_export`.
//! Invariants: the destination is absolute, its folder exists, it is not a folder; the file is written whole (a
//! temporary file next to it, renamed over it), so a reader never sees half a file; a failed write leaves no
//! temporary file behind.
//! - **The temporary file is created new** (`create_new`: `O_CREAT|O_EXCL` / `CREATE_NEW`, which never follows a
//!   symbolic link) under a random name, so a folder from outside (a cloned repository) cannot plant a link at the
//!   temporary name and have the bytes written through it elsewhere (the earlier fixed name
//!   `<name>.vw-export-tmp` was followed). The rename replaces the final name itself and never follows a link there.
//! - A destination the user chose in the native save dialog is the user's own choice, also when it is a link: the
//!   rename replaces that name in its folder.
//! - For a name derived from a Linux picker choice, publish only if vacant or the user confirms the replacement.

use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::{future::Future, pin::Pin};

use crate::error::{CoreError, ErrorCode};
use crate::pages::blocking;

/// A native save destination. A path chosen as typed can use the picker's own overwrite check.
pub struct SaveDestination {
    path: PathBuf,
    #[cfg(target_os = "linux")]
    confirm_overwrite: Option<Pin<Box<dyn Future<Output = bool> + Send>>>,
}

impl<P: AsRef<Path> + ?Sized> From<&P> for SaveDestination {
    fn from(path: &P) -> Self {
        path.as_ref().to_owned().into()
    }
}

impl From<PathBuf> for SaveDestination {
    fn from(path: PathBuf) -> Self {
        Self {
            path,
            #[cfg(target_os = "linux")]
            confirm_overwrite: None,
        }
    }
}

impl SaveDestination {
    /// A Linux destination derived from the picker's choice. Polls `confirm` only if a file already
    /// occupies the destination. A declined confirmation leaves that file intact.
    #[cfg(target_os = "linux")]
    pub fn confirm_overwrite(
        path: PathBuf,
        confirm: impl Future<Output = bool> + Send + 'static,
    ) -> Self {
        Self {
            path,
            confirm_overwrite: Some(Box::pin(confirm)),
        }
    }
}

fn write_error(error: &std::io::Error) -> CoreError {
    CoreError::new(
        ErrorCode::Internal,
        format!("the file could not be written: {error}"),
    )
}

/// Writes `bytes` to `destination` and returns the path written (for the answer).
/// # Errors
/// `invalidParams` for a relative path, missing folder or folder as the target; `internal` when the write fails;
/// `confirmationDeclined` when the person declines replacement of a file at a derived destination.
pub(crate) async fn write_whole(
    bytes: Vec<u8>,
    destination: impl Into<SaveDestination>,
) -> Result<String, CoreError> {
    let destination = destination.into();
    let target = destination.path;
    let bad = |why: &str| {
        CoreError::new(
            ErrorCode::InvalidParams,
            format!("cannot save there: {why}"),
        )
    };
    if !target.is_absolute() {
        return Err(bad("the path must be absolute"));
    }
    let folder = target.parent().ok_or_else(|| bad("no folder"))?;
    if !folder.is_dir() {
        return Err(bad("the folder does not exist"));
    }
    if target.is_dir() {
        return Err(bad("that is a folder"));
    }
    #[cfg(target_os = "linux")]
    let bytes = if let Some(confirm) = destination.confirm_overwrite {
        let new_target = target.clone();
        let (bytes, published) = blocking(move || {
            let result = vw_platform::atomic_file::publish_new_file(&new_target, &bytes);
            (bytes, result)
        })
        .await?;
        if published.map_err(|error| write_error(&error))? {
            return Ok(target.display().to_string());
        }
        if !confirm.await {
            return Err(CoreError::new(
                ErrorCode::ConfirmationDeclined,
                "the replacement was declined",
            ));
        }
        bytes
    } else {
        bytes
    };
    blocking(move || {
        vw_platform::atomic_file::replace_file(
            &target,
            &bytes,
            vw_platform::atomic_file::MetadataPolicy::NewFile,
        )
        .map_err(|error| write_error(&error))
        .map(|()| target.display().to_string())
    })
    .await?
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{SaveDestination, write_whole};
    use crate::error::ErrorCode;
    use std::fs;

    #[tokio::test]
    async fn a_vacant_derived_destination_is_written_without_confirmation() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("page.html");
        let destination = SaveDestination::confirm_overwrite(target.clone(), async {
            panic!("a new file needs no confirmation");
        });
        let path = write_whole(b"page".to_vec(), destination).await.unwrap();
        assert_eq!(path, target.display().to_string());
        assert_eq!(fs::read(&target).unwrap(), b"page");
    }

    #[tokio::test]
    async fn an_occupied_derived_destination_asks_before_replacing() {
        for replace in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let target = directory.path().join("chat.md");
            fs::write(&target, b"old").unwrap();
            let existing = target.clone();
            let destination = SaveDestination::confirm_overwrite(target.clone(), async move {
                assert_eq!(fs::read(&existing).unwrap(), b"old");
                replace
            });
            let result = write_whole(b"new".to_vec(), destination).await;
            if replace {
                assert_eq!(result.unwrap(), target.display().to_string());
                assert_eq!(fs::read(&target).unwrap(), b"new");
            } else {
                assert_eq!(result.unwrap_err().code, ErrorCode::ConfirmationDeclined);
                assert_eq!(fs::read(&target).unwrap(), b"old");
            }
            assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
        }
    }
}
