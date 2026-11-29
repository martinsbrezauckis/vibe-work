//! Cancellation-aware server readiness for an explicitly retried stuck chat.

use crate::stuck::RetryCancel;
use crate::{Command, Core, CoreError};

impl Core {
    pub(super) async fn wait_command_ready(
        &self,
        command: &Command,
        after: Option<u64>,
        cancel: Option<&mut RetryCancel>,
    ) -> Result<Option<u64>, CoreError> {
        if let Some(cancel) = cancel {
            tokio::select! {
                biased;
                _ = &mut cancel.receiver => Err(crate::stuck::cancelled_retry()),
                ready = self.wait_chat_server_ready(command, after) => ready,
            }
        } else {
            self.wait_chat_server_ready(command, after).await
        }
    }
}
