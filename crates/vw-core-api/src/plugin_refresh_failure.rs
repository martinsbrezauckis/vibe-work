//! Shared construction for an uncertain plugin reload after an open may have completed.

use crate::{CoreError, ErrorCode};

pub(super) fn uncertain_reload(message: &str) -> CoreError {
    let mut failure =
        CoreError::new(ErrorCode::ServerUnavailable, message).with_method("plugin/reload");
    failure.server_code = Some("pluginReloadUncertain".to_owned());
    failure
}
