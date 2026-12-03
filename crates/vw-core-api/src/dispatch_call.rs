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

use crate::queue_return::Refusal;

impl Core {
    #[expect(
        clippy::too_many_lines,
        reason = "Keep queue claim and reply reconciliation in send order"
    )]
    pub(crate) async fn send_call(&self, sending: Sending<'_>) -> Result<Reply, CoreError> {
        let method = sending.method;
        let params = sending.params;
        let _edit_guard = self.shared.queue_edits.enter(method).await?;
        let inserted = self.shared.queue_edits.before(method, params);
        let session = params["sessionId"].as_str();
        let abandon = if method == "session/turn/queue/edit/abandon" {
            if let Some(id) = session {
                let ticket = self
                    .shared
                    .queue_returns
                    .preserve_abandoned(id)
                    .ok_or_else(|| {
                        CoreError::new(
                            ErrorCode::Denied,
                            "These queued messages are being returned to the message box.",
                        )
                        .with_method(method)
                    })?;
                Some((id, ticket, self.shared.channels.key_of(id)))
            } else {
                None
            }
        } else {
            None
        };
        let resume = if method == "session/turn/queue/resume" {
            if let Some(id) = session {
                let mut settled = false;
                let generation = loop {
                    match self.shared.queue_returns.begin_resume(id) {
                        Ok(generation) => break generation,
                        Err(Refusal::Unsettled) if !settled => {
                            settled = true;
                            crate::queue_return::settle(&self.shared, id, true).await;
                        }
                        Err(refusal) => {
                            let message = match refusal {
                                Refusal::Returning => {
                                    "These queued messages are being returned to the message box, so they were not resumed."
                                }
                                Refusal::Resuming => "These queued messages are already resuming.",
                                Refusal::Unsettled => {
                                    "These queued messages could not be checked, so they were not resumed. Try Resume again."
                                }
                            };
                            return Err(
                                CoreError::new(ErrorCode::Denied, message).with_method(method)
                            );
                        }
                    }
                };
                Some((id, generation, self.shared.channels.key_of(id)))
            } else {
                None
            }
        } else {
            None
        };
        // Nothing may stay pending if this future is dropped before the reply.
        let mut guard = crate::queue_return::PendingGuard::new(
            &self.shared,
            abandon.map(|(_, ticket, _)| ticket),
            resume.map(|(id, generation, _)| (id.to_owned(), generation)),
        );
        // Capture before the read: a pre-timeout read must never settle a later Resume.
        let recovery_read = if method == "session/turn/queue/read" {
            session.and_then(|id| {
                self.shared
                    .queue_returns
                    .recovery_generation(id)
                    .map(|generation| (id, generation, self.shared.channels.key_of(id)))
            })
        } else {
            None
        };
        // A Desktop chat the folder check missed still never shows Vibe's raw validation text.
        let result =
            (self.send_raw(sending).await).map_err(|e| crate::desktop_chats::friendly(method, e));
        self.shared
            .queue_edits
            .after(method, params, inserted, &result);
        if let Some((_, ticket, _)) = abandon {
            self.shared
                .queue_returns
                .abandon_replied(ticket, result.is_ok());
            guard.abandon_done();
        }
        let definite = result.as_ref().is_err_and(|error| {
            error.code.is_refusal()
                || (error.code == ErrorCode::ServerError && error.server_code.is_some())
        });
        if let Some((id, generation, key)) = recovery_read
            && result.is_ok()
        {
            self.reconcile_resume_read(id, generation, key).await;
        }
        if let Some((id, generation, key)) = resume {
            self.shared
                .queue_returns
                .resume_replied(id, generation, result.is_ok(), definite);
            guard.resume_done();
            if definite {
                crate::queue_return::retry_observed(&self.shared, id);
            } else if !self.shared.queue_returns.resume_replaced(id, generation) {
                self.reconcile_resume_read(id, generation, key).await;
            }
        }
        if let Some((id, ticket, key)) = abandon {
            if definite && key.is_some() && self.shared.channels.key_of(id) == key {
                self.shared.queue_returns.abandon_not_paused(id, ticket);
                crate::queue_return::retry_observed(&self.shared, id);
            } else if result.is_ok() && key.is_some() && self.shared.channels.key_of(id) == key {
                let read = tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    self.shared.channels.request(
                        "session/turn/queue/read",
                        serde_json::json!({"sessionId":id}),
                    ),
                )
                .await;
                if self.shared.channels.key_of(id) == key {
                    match read {
                        Ok(Ok(value)) if value["queue"]["paused"] == false => {
                            self.shared.queue_returns.abandon_not_paused(id, ticket);
                            crate::queue_return::retry_observed(&self.shared, id);
                        }
                        Ok(Ok(value)) if value["queue"]["paused"] == true => {
                            self.shared.queue_returns.abandon_paused(id, ticket);
                        }
                        _ => {}
                    }
                }
            }
        }
        result
    }

    /// A bound, ordered read settles delivery, never schedules a drain, and cannot use a
    /// detached snapshot or migrate to a replacement channel between routing and the request.
    async fn reconcile_resume_read(
        &self,
        id: &str,
        generation: u64,
        key: Option<crate::channels::ChannelKey>,
    ) {
        let Some((conn, current_key)) = self.shared.channels.bound_with_key(id) else {
            return;
        };
        if Some(current_key) != key {
            return;
        }
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            conn.request(
                "session/turn/queue/read",
                serde_json::json!({"sessionId":id}),
            ),
        )
        .await;
        if self.shared.channels.key_of(id) == key
            && let Ok(Ok(value)) = read
            && let Some(paused) = value["queue"]["paused"].as_bool()
        {
            self.shared
                .queue_returns
                .resume_read(id, generation, paused);
        }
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
