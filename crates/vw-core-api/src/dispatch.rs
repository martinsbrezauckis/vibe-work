//! The one dispatcher: every `Command` from either client is executed here, and every one that
//! reaches Vibe goes through the method gate. The HTTP routes and the Tauri
//! commands are thin adapters over [`Core::execute`].
//!
//! Depends on: `core::Shared` (gate, store, supervisor), `sessions`, `command`, `error`, `event`,
//! `view`. Called by: vw-debug-api routes, the Tauri bridge, tests.
//! Invariants:
//! - No path to the transport except `Gate::call` and `Gate::answer_callback`.
//! - Every failure is logged with the origin and command, never with params values, and published
//!   as a `refused` event when it is a refusal (nothing was sent).
//! - Every reply of Vibe's git listings goes through `secret_scrub` (no credentials in remote addresses).
//! - The Debug API origin acts as the user: the core supplies the confirmation token for it
//!   (`own_token`), except the vault, which needs a native answer. On the vault, every
//!   command first passes `vault_scope::admit`, which refuses the Debug API's user-only vault acts.
//! - The full-access alert follows a switch of a session, or a write of the default profile for new
//!   sessions, from a lower mode to Full access (`full_access_alert`); never a reopen or a start.
//! - A new registered copy's first `turn/start` receives one package setup fact after the user's text;
//!   only a successful send marks that fact delivered for this run.

use serde_json::{Value, json};
use tracing::warn;
#[path = "dispatch_browser_turn.rs"]
mod browser_turn;
#[path = "dispatch_forward.rs"]
mod forward;
#[cfg(test)]
#[path = "dispatch_future_size_tests.rs"]
mod future_size_tests;
#[path = "dispatch_retry_wait.rs"]
mod retry_wait;
#[cfg(test)]
#[path = "dispatch_retry_wait_test_seam.rs"]
pub(crate) mod retry_wait_test_seam;
#[cfg(test)]
pub(crate) use forward::explicit_start_policy;

use crate::command::{Command, CommandResult, Origin};
use crate::core::Core;
use crate::error::{CoreError, ErrorCode, clip};
use crate::event::CoreEvent;
use crate::plan::{Planned, plan};
use crate::sessions;
use crate::stuck::RetryCancel;
use crate::view::{AnomalyReport, CallbackInfo};

impl Core {
    /// Executes one command for `origin`.
    ///
    /// # Errors
    /// [`CoreError`] with a stable code: gate refusals (`denied`, `invalidParams`,
    /// `confirmationRequired`, ...), `notFound` for sessions not loaded, `serverUnavailable`,
    /// `timeout` and `serverError` for transport failures.
    pub async fn execute(
        &self,
        origin: Origin,
        command: Command,
    ) -> Result<CommandResult, CoreError> {
        if let Command::RetryReopen { session_id } = &command {
            return match self.shared.stuck.register_retry(session_id) {
                crate::stuck::RetryRegistration::Running(guard, mut cancel) => {
                    let result = self
                        .execute_command_boxed(origin, command, Some(&mut cancel))
                        .await;
                    guard.publish(&result);
                    result
                }
                crate::stuck::RetryRegistration::Completed(outcome) => {
                    crate::stuck::coalesced_result(outcome).await
                }
            };
        }
        self.execute_command_boxed(origin, command, None).await
    }

    fn execute_command_boxed<'a>(
        &'a self,
        origin: Origin,
        command: Command,
        cancel: Option<&'a mut RetryCancel>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<CommandResult, CoreError>> + Send + 'a>,
    > {
        Box::pin(self.execute_command(origin, command, cancel))
    }

    async fn execute_command(
        &self,
        origin: Origin,
        command: Command,
        mut cancel: Option<&mut RetryCancel>,
    ) -> Result<CommandResult, CoreError> {
        let name = command.name();
        let generation = match self
            .wait_command_ready(&command, None, cancel.as_deref_mut())
            .await
        {
            Ok(generation) => generation,
            Err(error) => {
                self.note_failure(origin, name, &error);
                return Err(error);
            }
        };
        let Some(generation) = generation else {
            return Box::pin(self.execute_once(origin, command, cancel)).await;
        };
        // Each attempt has the full dispatch state. Keep it out of this retry wrapper's future,
        // which is also polled on the app's default-size worker stacks.
        let result =
            Box::pin(self.execute_once(origin, command.clone(), cancel.as_deref_mut())).await;
        // A holder check can fail before a chat mutation is sent. Retry once after a
        // newer ready generation; a failed resume or new-session start may have reached
        // Vibe and is never replayed.
        let retry = match (&command, &result) {
            (
                Command::StartTurn { .. }
                | Command::RetryReopen { .. }
                | Command::ContinueInNewSession { .. },
                Err(CoreError {
                    code: ErrorCode::ServerUnavailable,
                    method,
                    ..
                }),
            ) => method.is_none(),
            _ => false,
        };
        if !retry {
            return result;
        }
        if let Err(error) = self
            .wait_command_ready(&command, Some(generation), cancel.as_deref_mut())
            .await
        {
            self.note_failure(origin, name, &error);
            return Err(error);
        }
        Box::pin(self.execute_once(origin, command, cancel)).await
    }

    async fn execute_once(
        &self,
        origin: Origin,
        command: Command,
        mut cancel: Option<&mut RetryCancel>,
    ) -> Result<CommandResult, CoreError> {
        let name = command.name();
        if let Some(error) = crate::stops::stale_interrupt_error(&self.shared, &command) {
            return Err(error);
        }
        // A steer for a turn that is not the chat's running one is refused before anything is opened or sent.
        if let Some(error) = crate::stops::steer_error(&self.shared, &command) {
            return Err(error);
        }
        #[cfg(test)]
        if let Command::RetryReopen { session_id } = &command
            && retry_wait_test_seam::take(session_id)
        {
            assert!(self.shared.supervisor.kill_now());
            return Err(CoreError::new(
                ErrorCode::ServerUnavailable,
                "test: first retry lost its server before admission",
            ));
        }
        // Unlock chooses the exclusive hold. RefreshPlugins and marketplace removal await a
        // cancellation-safe refresh worker, which owns admission across reload and continuation.
        // The marketplace's other requests keep their command admission.
        let _admission = if matches!(
            &command,
            Command::CancelReopen { .. }
                | Command::Keys {
                    request: crate::KeyRequest::UnlockVault { .. }
                }
                | Command::RefreshPlugins { .. }
                | Command::Marketplace {
                    request: crate::market_view::MarketRequest::Remove { .. }
                }
        ) {
            None
        } else {
            let admission = crate::command_admission::read(&self.shared);
            let guard = if let Some(cancel) = cancel.as_deref_mut() {
                tokio::select! {
                    biased;
                    _ = &mut cancel.receiver => {
                        let error = crate::stuck::cancelled_retry();
                        self.note_failure(origin, name, &error);
                        return Err(error);
                    }
                    result = admission => result?,
                }
            } else {
                admission.await?
            };
            Some(guard)
        };
        // A Stop counts before it waits for anything (`stops.rs`).
        let stopping = crate::stops::requested(&self.shared, &command);
        // Calls the Stop ended while the browser was paused answer the agent before the interrupt follows.
        for id in &stopping {
            self.shared.paused_tools.answers_delivered(id).await;
            self.shared
                .paused_tools
                .answers_delivered(&self.shared.channels.canonical(id))
                .await;
        }
        crate::secret_scan::note_command(&self.shared, &command);
        let stale_retry = matches!(&command, Command::Call { method, params, .. }
            if method == "turn/retry"
                && params["sessionId"].as_str().is_some_and(|id| self.retry_has_moved(id, params)));
        // A cached retry is not a new person message and cannot resume a newer turn's tools.
        if !stale_retry {
            crate::paused_tools_commands::note_command(&self.shared, &command);
        }
        // A Debug API pick names its target or is refused by name, before the session lease or any native work.
        let unanswered = match &command {
            Command::AnswerCallback { callback_id, .. } => {
                crate::ask::cards::ensure_unanswered(&self.shared, callback_id)
            }
            _ => Ok(()),
        };
        let lease = match unanswered.and_then(|()| crate::preview_pick::admit(origin, &command)) {
            Ok(()) => {
                if let Some(cancel) = cancel.as_deref_mut() {
                    tokio::select! {
                        biased;
                        _ = &mut cancel.receiver => Err(crate::stuck::cancelled_retry()),
                        result = self.session_change_lease(&command) => result,
                    }
                } else {
                    self.session_change_lease(&command).await
                }
            }
            Err(error) => Err(error),
        };
        // Boxed once per command (clippy large_futures): the dispatcher's future holds the state of every command
        // kind and was at the 16 KiB limit; filing hooks in `forward` crossed it.
        let result = match lease {
            Ok(_lease) => Box::pin(self.dispatch(origin, command, cancel)).await,
            Err(error) => Err(error),
        }
        .map_err(|error| self.not_installed_reason(error));
        crate::stops::finished(
            &self.shared,
            &stopping,
            crate::stops::took(&result, &stopping),
        );
        if let Err(error) = &result {
            self.note_failure(origin, name, error);
        }
        result
    }

    /// while Vibe is not installed every server-bound command fails at once with `serverUnavailable`;
    /// it then says why in the supervisor's words, with the reason word `notInstalled` (the transport only knows
    /// "no ready server").
    fn not_installed_reason(&self, mut error: CoreError) -> CoreError {
        // A specific local refusal (for example a chat that could not apply new settings) is not a transport
        // failure, even if the supervisor also reports that no server is installed.
        if error.code == ErrorCode::ServerUnavailable
            && error.server_code.is_none()
            && let vw_supervisor::SupervisorState::NotInstalled { reason } =
                &*self.shared.supervisor.state().borrow()
        {
            error.message.clone_from(reason);
            error.server_code = Some("notInstalled".to_owned());
        }
        error
    }

    /// Logs a failure with its origin and publishes it as a `refused` event when nothing was
    /// sent. `execute` calls it for every failed command; adapters call it for failures of their
    /// own (a registered UI route). Method names are clipped already (`CoreError`).
    pub fn note_failure(&self, origin: Origin, command: &str, error: &CoreError) {
        if matches!(
            error.method.as_deref(),
            Some("turn/interrupt" | "session/subagents/interrupt")
        ) {
            use serde::Deserialize;
            let server_code = error.server_code.as_deref().map(|code| {
                if matches!(code, "sessionHeld" | "notInstalled" | "stopped") {
                    return code;
                }
                let parsed = vw_protocol::ProtocolErrorCode::deserialize(
                    serde::de::value::StrDeserializer::<serde::de::value::Error>::new(code),
                );
                match parsed {
                    Ok(vw_protocol::ProtocolErrorCode::Unrecognized(_)) | Err(_) => "unknown",
                    Ok(_) => code,
                }
            });
            warn!(origin = origin.as_str(), command, method = ?error.method,
                code = error.code.as_str(), server_code = ?server_code,
                reason = ?clip(&error.message, 300), "core: command failed");
        } else {
            warn!(origin = origin.as_str(), command, method = ?error.method,
                code = error.code.as_str(), reason = ?clip(&error.message, 300),
                "core: command failed");
        }
        if error.is_refusal_event() {
            self.shared.emit(CoreEvent::Refused {
                origin,
                command: command.to_owned(),
                method: error.method.clone(),
                code: error.code.as_str().to_owned(),
                reason: clip(&error.message, 300),
            });
        }
    }

    fn cached_stuck_history(&self, command: &Command) -> Option<Result<CommandResult, CoreError>> {
        let Command::RefreshSession { session_id } = command else {
            return None;
        };
        if !self.shared.stuck.is_stuck(session_id) {
            return None;
        }
        // No new events can arrive from a channel that could not reopen. Keep its saved
        // history readable and mark it stale instead of waiting on that wedged server.
        Some(sessions::snapshot(&self.shared, session_id).map(|snapshot| CommandResult::Session {
            snapshot,
            detail: json!({"stale": true, "reason": "Showing the last saved chat history while Vibe recovers."}),
        }))
    }

    fn preflight_refusal(&self, command: &Command) -> Option<CoreError> {
        // Only worktrees start may set an agent worktree; local skills and temporary-chat
        // folders also have to be refused before any server request is planned.
        crate::worktrees::raw_worktree_refusal(command)
            .or_else(|| crate::skills_local::raw_local_skill_refusal(command))
            .or_else(|| crate::new_chat::start_folder_refusal(&self.shared, command))
    }

    async fn dispatch(
        &self,
        origin: Origin,
        command: Command,
        cancel: Option<&mut RetryCancel>,
    ) -> Result<CommandResult, CoreError> {
        // on the vault the Debug API has the agent's rights only; a user-only vault act it asks for (directly
        // or through a window command under its UI-control capability) is refused here, before anything runs.
        let origin = crate::vault_scope::admit(&self.shared, origin, &command).await?;
        if let Some(refusal) = self.preflight_refusal(&command) {
            return Err(refusal);
        }
        if let Some(result) = self.intercept_proxy_write(origin, &command).await {
            return result;
        }
        // Calls the core answers itself (`tools/list`; `config/fields/read` without a chat).
        if let Some(result) = self.answered_by_core(origin, &command).await {
            return result;
        }
        if let Some(result) = self.cached_stuck_history(&command) {
            return result;
        }
        match plan(command) {
            Planned::Session { method, params } => self.session_call(origin, method, params).await,
            Planned::Forward {
                method,
                mut params,
                token,
                trusted_access_switch,
            } => {
                let _interruption = if method == "turn/interrupt" {
                    self.shared.agent_tools.as_ref().and_then(|tools| {
                        params
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .map(|id| tools.on_demand.interrupting(id))
                    })
                } else {
                    None
                };
                let browser_start = self.start_browser_turn(&method, &params);
                let setup_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let setup_candidate = if method == "turn/start" {
                    if let Some(id) = &setup_id {
                        self.first_turn_setup(id).await
                    } else {
                        None
                    }
                } else {
                    None
                };
                let mut setup_guard = if setup_candidate.is_some() {
                    Some(self.shared.worktrees.setup_sent.lock().await)
                } else {
                    None
                };
                let setup_first = if let (Some(guard), Some(id)) = (&setup_guard, &setup_id)
                    && !guard.contains(id)
                {
                    setup_candidate
                } else {
                    None
                };
                if let Some(Some(line)) = &setup_first
                    && let Some(message) = params.get_mut("message").and_then(Value::as_array_mut)
                {
                    message.push(json!({"type": "text", "text": line}));
                }
                // Boxed like `forward`: the forwarding sequence would otherwise sit in this future.
                let mut reply = match Box::pin(self.forward_with_access_switch(
                    origin,
                    &method,
                    params,
                    token,
                    trusted_access_switch,
                    None,
                ))
                .await
                {
                    Ok(reply) => reply,
                    Err(error) => {
                        if let Some(id) = &browser_start {
                            self.release_failed_browser_turn(id).await;
                        }
                        return Err(error);
                    }
                };
                crate::network_raw::mask_reply(&method, &mut reply.result);
                if setup_first.is_some()
                    && let (Some(guard), Some(id)) = (&mut setup_guard, setup_id)
                {
                    guard.insert(id);
                }
                Ok(CommandResult::Reply {
                    result: reply.result,
                    client_user_message_id: reply.client_user_message_id,
                    user_entry_ids: reply.user_entry_ids,
                })
            }
            // Boxed (clippy large_futures): the local commands' state exceeds 16 KiB when
            // project commands join the other local commands.
            Planned::Local(command) => {
                Box::pin(self.local_with_cancel(origin, command, cancel)).await
            }
        }
    }

    /// Commands the core answers itself, or with a dedicated gate entry point.
    #[cfg(test)]
    pub(crate) async fn local(
        &self,
        origin: Origin,
        command: Command,
    ) -> Result<CommandResult, CoreError> {
        self.local_with_cancel(origin, command, None).await
    }

    #[allow(clippy::too_many_lines, reason = "exhaustive local command routing")]
    async fn local_with_cancel(
        &self,
        origin: Origin,
        command: Command,
        cancel: Option<&mut RetryCancel>,
    ) -> Result<CommandResult, CoreError> {
        match command {
            Command::GithubReads { request } => self.github_reads(request).await,
            Command::AskGrants { request } => self.ask_grants(request).await,
            Command::ChromeControl { request } => self.chrome_control(origin, request).await,
            Command::VibeRules { request } => self.vibe_rules(origin, request).await,
            Command::Feedback { request } => Ok(CommandResult::Feedback {
                view: self.feedback(origin, request).await?,
            }),
            Command::KeepAwake { request } => self.keep_awake(request).await,
            Command::PausedTools { request } => {
                crate::paused_tools_commands::run(&self.shared, request)
            }
            Command::Knowledge { request } => self.knowledge(request).await,
            Command::NewChat { request } => self.new_chat(origin, request).await,
            Command::SecretScan { request } => self.secret_scan(request).await,
            Command::DeveloperPermissions { enabled } => {
                self.developer_permissions(origin, enabled).await
            }
            Command::ListSessions {
                limit,
                cursor,
                include_archived,
            } => {
                self.list_sessions(origin, limit, cursor, include_archived)
                    .await
            }
            Command::DismissSubagentStopNotice {
                session_id,
                notice_id,
            } => {
                self.shared
                    .store
                    .dismiss_subagent_stop(&session_id, &notice_id);
                Ok(CommandResult::Done {})
            }
            Command::ReadSession { session_id } => Ok(CommandResult::Session {
                snapshot: sessions::snapshot(&self.shared, &session_id)?,
                detail: Value::Null,
            }),
            Command::ConsumeRelayErrorReceipt {
                receipt,
                session_id,
                error_type,
            } => crate::receipt_command::consume(
                origin,
                crate::command_origin::debug_api_acts(&self.shared, origin),
                &receipt,
                &session_id,
                &error_type,
            ),
            Command::AnswerCallback {
                session_id,
                callback_id,
                output,
            } => {
                crate::ask::cards::answer(&self.shared, origin, session_id, callback_id, output)
                    .await
            }
            Command::ListCallbacks {} => Ok(CommandResult::Callbacks {
                open: self
                    .shared
                    .gate
                    .open_callbacks()
                    .into_iter()
                    .map(CallbackInfo::from)
                    .filter(|callback| {
                        callback.kind != "approval"
                            || self
                                .shared
                                .asks
                                .get(&format!("callback:{}", callback.callback_id))
                                .is_some()
                    })
                    .chain(crate::ask::tool_calls::open(&self.shared))
                    .collect(),
            }),
            Command::RequestConfirmation { method, params } => {
                let session =
                    crate::session_ownership::check_delete(&self.shared, &method, &params).await?;
                let requester = crate::command::requester(origin);
                if requester == vw_gate::Requester::Window
                    && let Some(session) = session
                {
                    self.shared.confirmer.prepare_delete(
                        &params,
                        &self.shared.names,
                        &self.shared.store,
                        &session,
                    );
                }
                let token = self
                    .shared
                    .gate
                    .request_confirmation_as(&method, &params, requester)
                    .await
                    .map_err(|e| CoreError::from_gate(&method, &e))?;
                Ok(CommandResult::Confirmation {
                    token: token.as_str().to_owned(),
                })
            }
            Command::ViewSession { session_id } => self.view_session(origin, session_id).await,
            Command::RetryReopen { session_id } => {
                if let Some(cancel) = cancel {
                    self.retry_reopen_with_cancel(origin, &session_id, cancel)
                        .await
                } else {
                    self.retry_reopen(origin, &session_id).await
                }
            }
            Command::CancelReopen { session_id } => Ok(self.cancel_reopen(&session_id)),
            Command::ContinueInNewSession { session_id } => {
                Box::pin(self.continue_in_new(origin, &session_id)).await
            }
            Command::ReadStatus {} => Ok(CommandResult::Status {
                status: self.status(),
            }),
            Command::CopyText { text } => {
                if text.len() > 1_000_000 {
                    return Err(CoreError::new(
                        ErrorCode::InvalidParams,
                        "clipboard text exceeds one million bytes",
                    ));
                }
                self.shared
                    .config
                    .clipboard
                    .as_ref()
                    .ok_or_else(|| CoreError::new(ErrorCode::Internal, "clipboard is unavailable"))?
                    .write_text(text)
                    .await
                    .map_err(|_| CoreError::new(ErrorCode::Internal, "clipboard is unavailable"))?;
                Ok(CommandResult::Done {})
            }
            Command::CopyPicture { png } => self.copy_picture(&png).await,
            Command::SavePicture { png, destination } => {
                self.save_picture(origin, &png, &destination).await
            }
            Command::ReadAnomalies { session_id } => self.anomalies(session_id),
            Command::Keys { request } => crate::key_replace::execute(&self.shared, request).await,
            Command::Vibe { request } => {
                crate::vibe_install::execute(
                    self.shared.config.vibe_install.as_ref(),
                    origin,
                    request,
                )
                .await
            }
            other => self.feature(origin, other).await,
        }
    }

    /// The feature tabs' commands (terminals, instructions, documents, speech, Changes, preview): each has its
    /// own handler module; split out so `local` stays one screen long.
    #[allow(clippy::too_many_lines, reason = "exhaustive typed command routing")]
    async fn feature(&self, origin: Origin, command: Command) -> Result<CommandResult, CoreError> {
        match command {
            Command::CancelOrphanedQueueEdit {
                session_id,
                queue_item_id,
            } => {
                if origin != Origin::Ui {
                    return Err(CoreError::new(
                        ErrorCode::Denied,
                        "Only the app window can recover an edit.",
                    ));
                }
                let edit_id = self
                    .shared
                    .queue_edits
                    .edit_id(&session_id, &queue_item_id)
                    .ok_or_else(|| {
                        CoreError::new(ErrorCode::NotFound, "This edit is not tracked by the app.")
                    })?;
                self.forward(
                    origin,
                    "session/turn/queue/edit/cancel",
                    json!({
                        "sessionId": session_id, "queueItemId": queue_item_id, "editId": edit_id
                    }),
                    None,
                )
                .await?;
                Ok(CommandResult::Done {})
            }
            Command::DecideProtectedChange {
                session_id,
                proposal_id,
                approve,
                note,
            } => Ok(CommandResult::ProtectedChange {
                proposal: crate::protected_changes::decide(
                    &self.shared,
                    session_id,
                    proposal_id,
                    approve,
                    note,
                    if crate::command_origin::debug_api_acts(&self.shared, origin) {
                        vw_ask::AnsweredBy::DebugApi
                    } else {
                        vw_ask::AnsweredBy::Person
                    },
                )
                .await?,
            }),
            Command::RefreshPlugins { session_id } => {
                let pending = self.refresh_plugins(&session_id).await?;
                Ok(CommandResult::Reply {
                    result: json!({"pending": pending}),
                    client_user_message_id: None,
                    user_entry_ids: Vec::new(),
                })
            }
            Command::StopSession { session_id } => {
                Box::pin(crate::stop_tree::stop(self, &session_id)).await
            }
            Command::SetDefaultModel { model_alias } => {
                crate::default_model::set(&self.shared, &model_alias).await?;
                Ok(CommandResult::Reply {
                    result: json!({"modelAlias": model_alias}),
                    client_user_message_id: None,
                    user_entry_ids: Vec::new(),
                })
            }
            Command::CheckDefaultModel {} => Ok(CommandResult::Reply {
                result: crate::model_check::check(&self.shared).await?,
                client_user_message_id: None,
                user_entry_ids: Vec::new(),
            }),
            Command::Terminal { request } => self.terminal(request).await,
            Command::Instructions { request } => self.instructions(origin, request).await,
            // Boxed: a bring holds its plan across awaits, which would grow every command's future.
            Command::ImportSetup { request } => Ok(CommandResult::ImportSetup {
                result: Box::pin(self.import_setup(origin, request)).await?,
            }),
            Command::ProjectInstructions { request } => {
                self.project_instructions(origin, request).await
            }
            Command::Documents { request } => {
                crate::documents::execute(&self.shared, request).await
            }
            Command::Speech { request } => self.speech(origin, request).await,
            Command::Libraries { request } => crate::work::libraries(&self.shared, request).await,
            Command::Images { request } => Ok(crate::work::images(&self.shared, &request)),
            Command::Changes { request } => Ok(CommandResult::Changes {
                result: self.changes(origin, request).await?,
            }),
            Command::LineComments { request } => self.line_comments(request).await,
            Command::Preview { request } => self.preview(request).await,
            Command::Browser { request } => self.browser(origin, request).await,
            Command::Pages { request } => self.pages(origin, request).await,
            Command::Projects { request } => self.projects(origin, request).await,
            Command::Files { request } => self.files(origin, request).await,
            Command::Connectors { request } => self.connectors(origin, request).await,
            Command::Skills { request } => Ok(CommandResult::Skills {
                result: self.skills(origin, request).await?,
            }),
            Command::SkillsLocal { request } => Ok(CommandResult::SkillsLocal {
                result: Box::pin(self.skills_local(origin, request)).await?,
            }),
            Command::Marketplace { request } => self.marketplace(origin, request).await,
            Command::Worktrees { request } => Ok(CommandResult::Worktrees {
                result: self.worktrees(origin, request).await?,
            }),
            Command::GitBrowser { request } => Ok(CommandResult::GitBrowser {
                result: self.git_browser(request).await?,
            }),
            Command::Git { request } => Ok(CommandResult::Git {
                result: self.git(origin, request).await?,
            }),
            Command::Processes { request } => Ok(CommandResult::Processes {
                result: self.processes(origin, request).await?,
            }),
            Command::Secrets { request } => {
                let mut result = crate::secrets::execute(&self.shared, request).await?;
                if origin == Origin::DebugApi {
                    crate::title_guard::withhold_listing(&self.shared, &mut result);
                }
                Ok(CommandResult::Secrets { result })
            }
            Command::Safety { request } => Ok(CommandResult::Safety {
                result: crate::safety::execute(&self.shared, request)?,
            }),
            Command::Network { request } => Ok(CommandResult::Network {
                result: self.network(origin, request).await?,
            }),
            Command::PickFolder { path } => self.pick_folder(origin, &path),
            Command::SessionTools { request } => Ok(CommandResult::SessionTools {
                result: self.session_tools(origin, request).await?,
            }),
            Command::PromptHistory { text, session_id } => {
                crate::prompt_history_command::execute(&self.shared, text, session_id).await
            }
            Command::Search { request } => Ok(CommandResult::Search {
                result: self.search(request).await?,
            }),
            other => Err(CoreError::new(
                ErrorCode::Internal,
                format!("{} has no local handler", other.name()),
            )),
        }
    }

    /// `pickFolder`: the Debug API's "Choose folder". The window is refused (it uses the native
    /// dialog, see `Command::PickFolder`).
    fn pick_folder(&self, origin: Origin, path: &str) -> Result<CommandResult, CoreError> {
        if origin != Origin::DebugApi {
            return Err(CoreError::new(
                ErrorCode::Denied,
                "the window chooses folders in the native dialog (Choose folder)",
            ));
        }
        self.register_picked_folder(std::path::Path::new(path))
            .map_err(|error| {
                CoreError::new(
                    ErrorCode::InvalidParams,
                    format!("cannot use that folder: {error}"),
                )
            })?;
        Ok(CommandResult::Done {})
    }

    fn anomalies(&self, session_id: String) -> Result<CommandResult, CoreError> {
        let anomalies = self
            .shared
            .store
            .anomalies(&session_id)
            .ok_or_else(|| CoreError::not_loaded(&session_id))?;
        let counts = anomalies.counts();
        Ok(CommandResult::Anomalies {
            report: AnomalyReport {
                session_id,
                counts: counts.into(),
                significant: counts.significant(),
                recent: anomalies.recent().into_iter().map(Into::into).collect(),
            },
        })
    }
}
