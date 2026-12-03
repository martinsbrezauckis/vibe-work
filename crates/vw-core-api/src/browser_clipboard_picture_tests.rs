//! The agent browser's picture clipboard limits stay 262,144 bytes, writing and reading, while the person's own
//! diagram picture copy may be larger. Goes through the agent route itself (`run`) with a stand-in clipboard that
//! stores rich content and never decodes it, so only the size and header bounds are exercised.
use super::*;
use crate::{Command, CommandResult, Origin};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use vw_platform::clipboard::{ClipboardBackend, ClipboardError, ClipboardService};
use vw_platform::clipboard_content::{ClipboardContent, ClipboardFormat};

const AGENT_LIMIT: usize = 262_144;

#[derive(Clone, Default)]
struct Shelf(Arc<Mutex<Option<ClipboardContent>>>);

impl ClipboardBackend for Shelf {
    fn set_text(&mut self, _: &str) -> Result<(), ClipboardError> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
    fn get_text(&mut self) -> Result<String, ClipboardError> {
        Err(ClipboardError::Operation)
    }
    fn clear(&mut self) -> Result<(), ClipboardError> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
    fn get_content(&mut self, _: ClipboardFormat) -> Result<ClipboardContent, ClipboardError> {
        self.0
            .lock()
            .unwrap()
            .clone()
            .ok_or(ClipboardError::Operation)
    }
    fn set_content(&mut self, content: &ClipboardContent) -> Result<(), ClipboardError> {
        *self.0.lock().unwrap() = Some(content.clone());
        Ok(())
    }
}

/// A PNG signature and a 1x1 header, then zero bytes up to `len`.
fn png_of_len(len: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0".to_vec();
    bytes.resize(len, 0);
    bytes
}

fn write_rich(png: &[u8]) -> Value {
    json!({"action": "clipboard.write_rich", "mime": "image/png", "base64": STANDARD.encode(png)})
}

#[tokio::test]
async fn the_agent_route_writes_and_reads_a_picture_only_up_to_256_kib() {
    let shelf = Shelf::default();
    let service = Arc::new(
        ClipboardService::with_backend(Box::new(shelf.clone()), Duration::from_secs(30)).unwrap(),
    );
    let core = crate::offline_core::start_with("agent-picture-limits", |config, _| {
        config.clipboard = Some(service.clone());
    })
    .await;

    // Writing: exactly the limit passes and reads back the same bytes; one byte more is refused before the clipboard.
    let at_limit = png_of_len(AGENT_LIMIT);
    let done = run(&core.shared, &write_rich(&at_limit)).await.unwrap();
    assert_eq!(done["matchesRequestedBytes"], true);
    assert_eq!(done["bytes"], AGENT_LIMIT);
    assert!(
        run(&core.shared, &write_rich(&png_of_len(AGENT_LIMIT + 1)))
            .await
            .is_err()
    );
    assert!(
        run(&core.shared, &write_rich(&png_of_len(300_000)))
            .await
            .is_err()
    );
    assert!(shelf.0.lock().unwrap().as_ref() == Some(&ClipboardContent::Png(at_limit)));

    // Reading: a picture the person copied above the agent's limit is not handed to the agent, whatever its size.
    let read = json!({"action": "clipboard.read_rich", "mime": "image/png"});
    assert!(run(&core.shared, &read).await.is_ok());
    for len in [AGENT_LIMIT + 1, 300_000, 4_194_304] {
        let copied = core
            .execute(
                Origin::Ui,
                Command::CopyPicture {
                    png: STANDARD.encode(png_of_len(len)),
                },
            )
            .await
            .unwrap();
        assert!(matches!(copied, CommandResult::Done {}));
        assert!(
            run(&core.shared, &read).await.is_err(),
            "the agent reads no picture of {len} bytes"
        );
    }
    core.shutdown().await;
    service.shutdown().await;
}
