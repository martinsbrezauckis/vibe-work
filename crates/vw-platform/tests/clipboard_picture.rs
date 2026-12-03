//! The person's own picture copy may be larger than what the agent browser may write or read: the limit travels with
//! the request. Deterministic in-memory backend; no desktop clipboard is touched.
#![allow(clippy::unwrap_used)]
use std::sync::{Arc, Mutex};
use std::time::Duration;
use vw_platform::clipboard::{ClipboardBackend, ClipboardError, ClipboardService};
use vw_platform::clipboard_content::{ClipboardContent, ClipboardFormat};

const AGENT_LIMIT: usize = 262_144;
const PERSON_LIMIT: usize = 4_194_304;

/// A PNG header for a 1x1 image (signature and `IHDR` only), then zero bytes up to `len`. The fake backend never
/// decodes, and the size checks read only the header.
fn png_of_len(len: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0".to_vec();
    bytes.resize(len, 0);
    bytes
}

#[derive(Clone, Default)]
struct Shelf(Arc<Mutex<Option<ClipboardContent>>>);

struct Memory {
    shelf: Shelf,
    /// What the read-back returns instead of what was written (another program won the clipboard).
    swap: Option<ClipboardContent>,
}

impl ClipboardBackend for Memory {
    fn set_text(&mut self, _: &str) -> Result<(), ClipboardError> {
        *self.shelf.0.lock().unwrap() = None;
        Ok(())
    }
    fn get_text(&mut self) -> Result<String, ClipboardError> {
        Err(ClipboardError::Operation)
    }
    fn clear(&mut self) -> Result<(), ClipboardError> {
        *self.shelf.0.lock().unwrap() = None;
        Ok(())
    }
    fn get_content(&mut self, _: ClipboardFormat) -> Result<ClipboardContent, ClipboardError> {
        if let Some(other) = &self.swap {
            return Ok(other.clone());
        }
        self.shelf
            .0
            .lock()
            .unwrap()
            .clone()
            .ok_or(ClipboardError::Operation)
    }
    fn set_content(&mut self, c: &ClipboardContent) -> Result<(), ClipboardError> {
        *self.shelf.0.lock().unwrap() = Some(c.clone());
        Ok(())
    }
}

fn service(swap: Option<ClipboardContent>) -> (ClipboardService, Shelf) {
    let shelf = Shelf::default();
    let service = ClipboardService::with_backend(
        Box::new(Memory {
            shelf: shelf.clone(),
            swap,
        }),
        Duration::from_secs(5),
    )
    .unwrap();
    (service, shelf)
}

fn held(shelf: &Shelf) -> Option<usize> {
    match shelf.0.lock().unwrap().as_ref() {
        Some(ClipboardContent::Png(bytes)) => Some(bytes.len()),
        _ => None,
    }
}

#[tokio::test]
async fn a_picture_copy_takes_up_to_four_mebibytes_and_not_one_byte_more() {
    let (service, shelf) = service(None);
    service.write_picture(png_of_len(300_000)).await.unwrap();
    assert_eq!(held(&shelf), Some(300_000));
    service
        .write_picture(png_of_len(PERSON_LIMIT))
        .await
        .unwrap();
    assert_eq!(held(&shelf), Some(PERSON_LIMIT));
    assert!(
        service
            .write_picture(png_of_len(PERSON_LIMIT + 1))
            .await
            .is_err()
    );
    assert_eq!(
        held(&shelf),
        Some(PERSON_LIMIT),
        "a refusal changes nothing"
    );
    service.shutdown().await;
}

#[tokio::test]
async fn a_picture_copy_that_does_not_read_back_the_same_picture_is_an_error() {
    let other = ClipboardContent::Png(png_of_len(80));
    let (service, _) = service(Some(other));
    assert!(service.write_picture(png_of_len(300_000)).await.is_err());
    service.shutdown().await;
}

#[tokio::test]
async fn the_agent_limits_are_not_raised_by_the_picture_copy() {
    let (service, shelf) = service(None);
    // Write: exactly the limit passes, one byte more is refused, and a size only the person may copy is refused.
    service
        .write_content(ClipboardContent::Png(png_of_len(AGENT_LIMIT)))
        .await
        .unwrap();
    for len in [AGENT_LIMIT + 1, 300_000, PERSON_LIMIT] {
        assert!(
            service
                .write_content(ClipboardContent::Png(png_of_len(len)))
                .await
                .is_err(),
            "the agent writes no {len} bytes"
        );
    }
    assert_eq!(held(&shelf), Some(AGENT_LIMIT));
    // Read: the same bound, also for a picture the person copied.
    assert!(service.read_content(ClipboardFormat::Png).await.is_ok());
    service.write_picture(png_of_len(300_000)).await.unwrap();
    assert!(
        service.read_content(ClipboardFormat::Png).await.is_err(),
        "the agent reads no 300000 bytes"
    );
    *shelf.0.lock().unwrap() = Some(ClipboardContent::Png(png_of_len(AGENT_LIMIT + 1)));
    assert!(service.read_content(ClipboardFormat::Png).await.is_err());
    *shelf.0.lock().unwrap() = Some(ClipboardContent::Png(png_of_len(AGENT_LIMIT)));
    assert!(service.read_content(ClipboardFormat::Png).await.is_ok());
    service.shutdown().await;
}
