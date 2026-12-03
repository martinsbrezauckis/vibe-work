//! Bounded HTML and PNG clipboard values shared by the serialized clipboard worker and native backend.
//! Called by explicit browser clipboard actions and by the person's own diagram picture copy; no page script or
//! clipboard monitor uses this module.
//! The PNG size bound travels with each request ([`PngLimit`]): the agent browser keeps 256 KiB when it writes and
//! when it reads, and only the person's own picture copy may carry [`PICTURE_MAX_BYTES`]. The byte bound is checked in
//! the worker for every backend, on what is written and on what is read back, never inside one shared constant.
use super::{
    COPY_WAIT, ClipboardBackend, ClipboardError, ClipboardService, NativeClipboard, Request,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::oneshot;
/// Supported non-plain clipboard formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardFormat {
    /// An HTML fragment.
    Html,
    /// A PNG image.
    Png,
}
/// The largest PNG the agent browser may write or read, in bytes.
const AGENT_PNG_MAX_BYTES: usize = 262_144;
/// The largest PNG the person's own picture copy (and a saved picture) may carry, in bytes: 4 MiB.
pub const PICTURE_MAX_BYTES: usize = 4_194_304;

/// Who asks, which sets the PNG byte bound of that one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PngLimit {
    /// The agent browser, writing or reading: [`AGENT_PNG_MAX_BYTES`].
    Agent,
    /// The person's own picture copy: [`PICTURE_MAX_BYTES`].
    Person,
}

impl PngLimit {
    const fn bytes(self) -> usize {
        match self {
            Self::Agent => AGENT_PNG_MAX_BYTES,
            Self::Person => PICTURE_MAX_BYTES,
        }
    }
}

/// Ordinary clipboard content, never a vault copy.
#[derive(Clone, PartialEq, Eq)]
pub enum ClipboardContent {
    /// UTF-8 HTML fragment.
    Html(String),
    /// Encoded PNG image.
    Png(Vec<u8>),
}
impl ClipboardContent {
    /// The representation carried by this value.
    #[must_use]
    pub fn format(&self) -> ClipboardFormat {
        match self {
            Self::Html(_) => ClipboardFormat::Html,
            Self::Png(_) => ClipboardFormat::Png,
        }
    }
    fn within(&self, limit: PngLimit) -> bool {
        match self {
            Self::Html(s) => s.len() <= 262_144,
            Self::Png(b) => b.len() <= limit.bytes() && png_dimensions(b).is_some(),
        }
    }
    /// The value when it is within the bounds of `limit`, else the failure every bound breach reports.
    pub(super) fn checked(self, limit: PngLimit) -> Result<Self, ClipboardError> {
        if self.within(limit) {
            Ok(self)
        } else {
            Err(ClipboardError::Operation)
        }
    }
}
impl ClipboardService {
    /// Reads one ordinary rich clipboard format, withholding a pending vault copy.
    /// # Errors
    /// Unsupported format, unavailable clipboard or pending secret copy.
    pub async fn read_content(
        &self,
        format: ClipboardFormat,
    ) -> Result<ClipboardContent, ClipboardError> {
        let (reply, response) = oneshot::channel();
        self.sender
            .send(Request::ReadContent(format, reply))
            .map_err(|_| ClipboardError::Unavailable)?;
        tokio::time::timeout(COPY_WAIT, response)
            .await
            .map_err(|_| ClipboardError::TimedOut)?
            .map_err(|_| ClipboardError::Unavailable)?
    }
    /// Writes ordinary rich content and returns the actual content read back.
    /// # Errors
    /// Invalid content, unavailable clipboard or unconfirmed write outcome.
    pub async fn write_content(
        &self,
        value: ClipboardContent,
    ) -> Result<ClipboardContent, ClipboardError> {
        self.write_with(value, PngLimit::Agent).await
    }
    /// Writes the person's own picture (a PNG of at most [`PICTURE_MAX_BYTES`]) and confirms by reading it back.
    /// Like any rich write it replaces the clipboard, a waiting vault copy included, and never reads that copy. The
    /// agent browser's limits are not affected: it still writes and reads at most 256 KiB.
    /// # Errors
    /// An invalid or oversized picture, an unavailable clipboard, or a read-back that is not the same picture (the
    /// clipboard may have changed).
    pub async fn write_picture(&self, png: Vec<u8>) -> Result<(), ClipboardError> {
        self.write_with(ClipboardContent::Png(png), PngLimit::Person)
            .await
            .map(|_| ())
    }
    async fn write_with(
        &self,
        value: ClipboardContent,
        limit: PngLimit,
    ) -> Result<ClipboardContent, ClipboardError> {
        let value = value.checked(limit)?;
        let (reply, response) = oneshot::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.sender
            .send(Request::WriteContent(
                value,
                limit,
                Arc::clone(&cancelled),
                reply,
            ))
            .map_err(|_| ClipboardError::Unavailable)?;
        match tokio::time::timeout(COPY_WAIT, response).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(ClipboardError::Unavailable),
            Err(_) => {
                cancelled.store(true, Ordering::Release);
                Err(ClipboardError::TimedOut)
            }
        }
    }
}
pub(super) fn write(
    backend: &mut dyn ClipboardBackend,
    value: &ClipboardContent,
    limit: PngLimit,
    cancelled: &AtomicBool,
    reply: oneshot::Sender<Result<ClipboardContent, ClipboardError>>,
) -> bool {
    if cancelled.load(Ordering::Acquire) || reply.is_closed() {
        return false;
    }
    if let Err(error) = backend.set_content(value) {
        let _ = reply.send(Err(error));
        return false;
    }
    let result = backend
        .get_content(value.format())
        .and_then(|actual| actual.checked(limit));
    let confirmed = result.as_ref().is_ok_and(|actual| same(actual, value));
    // The person's picture copy is confirmed or it is an error; the agent browser is told what is there either way.
    let result = if limit == PngLimit::Person && !confirmed {
        result.and(Err(ClipboardError::Operation))
    } else {
        result
    };
    if cancelled.load(Ordering::Acquire) || reply.is_closed() {
        if confirmed {
            let _ = backend.clear();
        }
        return true;
    }
    if reply.send(result).is_err() && confirmed {
        let _ = backend.clear();
    }
    true
}
fn same(a: &ClipboardContent, b: &ClipboardContent) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (ClipboardContent::Png(a), ClipboardContent::Png(b)) => decode(a)
            .ok()
            .zip(decode(b).ok())
            .is_some_and(|(a, b)| a == b),
        _ => false,
    }
}
/// The pixel size a PNG's header declares, when the bytes are a PNG within the clipboard's picture bounds: both sides
/// 1 to 8192 and at most 16,777,216 pixels. Only the header is read.
#[must_use]
pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    (width > 0
        && height > 0
        && width <= 8192
        && height <= 8192
        && u64::from(width) * u64::from(height) <= 16_777_216)
        .then_some((width, height))
}
fn decode(bytes: &[u8]) -> Result<image::RgbaImage, ClipboardError> {
    png_dimensions(bytes).ok_or(ClipboardError::Operation)?;
    image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map(image::DynamicImage::into_rgba8)
        .map_err(|_| ClipboardError::Operation)
}
pub(super) fn native_write(
    backend: &mut NativeClipboard,
    value: &ClipboardContent,
) -> Result<(), ClipboardError> {
    match value {
        ClipboardContent::Html(html) => {
            super::html::available()?;
            backend
                .clipboard()?
                .set_html(html, None)
                .map_err(|_| ClipboardError::Operation)
        }
        ClipboardContent::Png(bytes) => {
            let image = decode(bytes)?;
            let (width, height) = image.dimensions();
            backend
                .clipboard()?
                .set_image(arboard::ImageData {
                    width: width as usize,
                    height: height as usize,
                    bytes: image.into_raw().into(),
                })
                .map_err(|_| ClipboardError::Operation)
        }
    }
}
pub(super) fn native_read(
    backend: &mut NativeClipboard,
    format: ClipboardFormat,
) -> Result<ClipboardContent, ClipboardError> {
    // The byte bound is not checked here: the worker checks every read for the limit of whoever asked.
    match format {
        ClipboardFormat::Html => Ok(ClipboardContent::Html(super::html::read()?)),
        ClipboardFormat::Png => {
            let raw = backend
                .clipboard()?
                .get_image()
                .map_err(|_| ClipboardError::Operation)?;
            if raw.width > 8192
                || raw.height > 8192
                || raw.width.saturating_mul(raw.height) > 16_777_216
            {
                return Err(ClipboardError::Operation);
            }
            let image = image::RgbaImage::from_raw(
                u32::try_from(raw.width).map_err(|_| ClipboardError::Operation)?,
                u32::try_from(raw.height).map_err(|_| ClipboardError::Operation)?,
                raw.bytes.into_owned(),
            )
            .ok_or(ClipboardError::Operation)?;
            let mut bytes = std::io::Cursor::new(Vec::new());
            image
                .write_to(&mut bytes, image::ImageFormat::Png)
                .map_err(|_| ClipboardError::Operation)?;
            Ok(ClipboardContent::Png(bytes.into_inner()))
        }
    }
}
