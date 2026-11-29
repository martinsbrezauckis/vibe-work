//! Sends an admitted call, bounding session opens and cleaning up failed compaction.
//! Used by dispatch after applying chat choices; preserves the existing Stop and channel ordering.
use serde_json::Value;
use vw_gate::{ConfirmationToken, Reply};

use crate::core::Core;
use crate::dispatch_compaction::Compaction;
use crate::error::{CoreError, ErrorCode};

pub(crate) struct Sending<'a> {
    pub(crate) method: &'a str,
    pub(crate) params: &'a Value,
    pub(crate) token: Option<&'a ConfirmationToken>,
    pub(crate) stop: Option<u64>,
    pub(crate) opening: bool,
    pub(crate) compaction: Option<Compaction>,
    pub(crate) selected: Option<crate::model_choices::Choice>,
}

impl Core {
    pub(crate) async fn send_call(&self, sending: Sending<'_>) -> Result<Reply, CoreError> {
        let method = sending.method;
        let params = sending.params;
        let _edit_guard = self.shared.queue_edits.enter(method).await?;
        let inserted = self.shared.queue_edits.before(method, params);
        // A Desktop chat the folder check missed still never shows Vibe's raw validation text.
        let result =
            (self.send_raw(sending).await).map_err(|e| crate::desktop_chats::friendly(method, e));
        self.shared
            .queue_edits
            .after(method, params, inserted, &result);
        result
    }

    async fn send_raw(&self, sending: Sending<'_>) -> Result<Reply, CoreError> {
        let Sending {
            method,
            params,
            token,
            stop,
            opening,
            compaction,
            selected,
        } = sending;
        if let Some(reply) =
            crate::detached_reads::answer(&self.shared, method, params, token).await?
        {
            return Ok(reply);
        }
        if method == "config/model/write" {
            return Box::pin(crate::model_choices::pick(&self.shared, params, selected)).await;
        }
        let call = crate::worktrees_deleted::call(&self.shared, method, params, token, stop);
        if let Some(id) = params["sessionId"].as_str().filter(|_| opening) {
            let mut reply = None;
            self.bounded_open(id, async {
                let mut model_hold = crate::resume_models::begin(
                    &self.shared,
                    id,
                    self.shared.config.reopen_timeout,
                )?;
                let mut opened = call
                    .await
                    .map_err(|e| crate::config_validation::from_gate(&self.shared, method, &e))?;
                crate::interrupted_send::stop_recovered(
                    &self.shared,
                    id,
                    &mut opened.result,
                    &mut model_hold,
                )
                .await?;
                reply = Some(opened);
                Ok(())
            })
            .await?;
            return reply
                .ok_or_else(|| CoreError::new(ErrorCode::Internal, "resume without a reply"));
        }
        match call.await {
            Ok(reply) => {
                if method == "session/context/read" {
                    crate::context_composition::validate(&reply.result)?;
                }
                Ok(reply)
            }
            Err(error) => Err(crate::dispatch_compaction::failed(
                &self.shared,
                method,
                params,
                compaction,
                &error,
            )
            .await),
        }
    }
}
