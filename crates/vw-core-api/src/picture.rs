//! The diagram view's pictures: `copyPicture` puts the person's PNG on the native clipboard, and a picture is saved to
//! a file the person chose in the native save dialog (the app's `save_picture` command, [`Picture::save_to`]) or that
//! the Debug API named (`savePicture`, acting as the person).
//!
//! Depends on: `save_file` (the whole-file write), vw-platform (the clipboard and the PNG header check), base64.
//! Called by: `dispatch` (`copyPicture`, `savePicture`), the app's save-dialog command.
//! Invariants:
//! - A picture is checked before anything is copied or written: at most [`PICTURE_MAX_BYTES`] (4 MiB), the PNG
//!   signature, each side 1 to 8192 pixels and at most 16,777,216 pixels in all (the clipboard's own bounds). A
//!   refusal copies and writes nothing, and its text never quotes the picture.
//! - Only this copy of the person's own picture may use the larger clipboard limit. It is carried with the request
//!   (`ClipboardService::write_picture`); the agent browser's clipboard limits stay 256 KiB, writing and reading.
//! - The window never names a destination. `savePicture` is for the Debug API; the window gets `denied` and saves
//!   through the native dialog, whose chosen file the app hands to [`Picture::save_to`].

use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vw_platform::clipboard_content::{PICTURE_MAX_BYTES, png_dimensions};

use crate::command::{CommandResult, Origin};
use crate::core::Core;
use crate::error::{CoreError, ErrorCode};
use crate::save_file::SaveDestination;

/// The most base64 characters a picture of [`PICTURE_MAX_BYTES`] bytes takes; longer text is refused unread.
const MAX_BASE64: usize = PICTURE_MAX_BYTES.div_ceil(3) * 4;

/// A PNG that passed the checks in the module header.
pub struct Picture(Vec<u8>);

impl Picture {
    /// Decodes and checks a picture the window or the Debug API sent as base64 (no `data:` prefix).
    ///
    /// # Errors
    /// `invalidParams` when the text is too long or not base64, is over 4 MiB, is not a PNG, or its size is outside
    /// the limits.
    pub fn from_base64(png: &str) -> Result<Self, CoreError> {
        let refuse = |why: &str| CoreError::new(ErrorCode::InvalidParams, why);
        if png.len() > MAX_BASE64 {
            return Err(refuse("the picture is larger than 4 MiB"));
        }
        let bytes = STANDARD
            .decode(png)
            .map_err(|_| refuse("the picture is not valid base64"))?;
        if bytes.len() > PICTURE_MAX_BYTES {
            return Err(refuse("the picture is larger than 4 MiB"));
        }
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(refuse("the picture is not a PNG"));
        }
        if png_dimensions(&bytes).is_none() {
            return Err(refuse(
                "the picture's size is outside the limits: each side 1 to 8192 pixels, 16,777,216 pixels in all",
            ));
        }
        Ok(Self(bytes))
    }

    /// Writes the picture whole to `destination`, a file the person chose in the native save dialog, and returns the
    /// path written.
    ///
    /// # Errors
    /// `invalidParams` for a relative path, a missing folder or a folder as the target; `internal` when the write
    /// fails; `confirmationDeclined` when replacement of a file at a derived destination was declined.
    pub async fn save_to(
        self,
        destination: impl Into<SaveDestination>,
    ) -> Result<String, CoreError> {
        crate::save_file::write_whole(self.0, destination).await
    }
}

impl Core {
    /// `copyPicture`: the checked picture to the native clipboard, read back to confirm. Both origins may copy, as
    /// with `copyText`; a waiting vault copy is replaced as any rich write replaces it, and never read.
    pub(crate) async fn copy_picture(&self, png: &str) -> Result<CommandResult, CoreError> {
        let picture = Picture::from_base64(png)?;
        let unavailable = || CoreError::new(ErrorCode::Internal, "clipboard is unavailable");
        self.shared
            .config
            .clipboard
            .as_ref()
            .ok_or_else(unavailable)?
            .write_picture(picture.0)
            .await
            .map_err(|_| unavailable())?;
        Ok(CommandResult::Done {})
    }

    /// `savePicture`: the Debug API names `destination` (absolute, its folder existing); the window is denied.
    pub(crate) async fn save_picture(
        &self,
        origin: Origin,
        png: &str,
        destination: &str,
    ) -> Result<CommandResult, CoreError> {
        if origin != Origin::DebugApi {
            return Err(CoreError::new(
                ErrorCode::Denied,
                "the window saves a picture through the native save dialog",
            ));
        }
        let path = Picture::from_base64(png)?
            .save_to(Path::new(destination))
            .await?;
        Ok(CommandResult::PictureSaved { path })
    }
}
