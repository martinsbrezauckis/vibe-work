//! Firefox sharing add-on registration. The owned automation window uses its independent `BiDi` connection.
//! Firefox's `allowed_extensions` identity is independent of Chromium origins; no profile preference is changed.
use super::{FIREFOX_EXTENSION_ID, HOST_NAME, Path};

pub(super) fn manifest(helper: &Path) -> Vec<u8> {
    serde_json::to_vec_pretty(&serde_json::json!({
        "name": HOST_NAME, "description": "Vibe Work extension helper", "path": helper,
        "type": "stdio", "allowed_extensions": [FIREFOX_EXTENSION_ID],
    }))
    .unwrap_or_default()
}
