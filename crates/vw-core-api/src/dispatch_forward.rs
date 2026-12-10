//! Forwarded commands, confirmation tokens and profile restoration for the core dispatcher.
//! Depends on the existing gate, channels and session projection; called by Core dispatch methods.
//! Rechecks the Developer switch after awaited preparation, just before forwarding work.
use crate::changes::CleanupIssue;
use crate::command::{CommandResult, Origin};
use crate::core::Core;
use crate::error::{CoreError, ErrorCode};
use crate::sessions;
use serde_json::{Value, json};
use vw_gate::{ConfirmationToken, GateError, Reply, TRUSTED_SURFACE_METHODS};

/// Give a new chat an explicit Accept edits policy when its own-home default is absent or
/// unreadable. A configured Full default keeps its existing Vibe startup and confirmation path.
/// An empty (`null`) agent config is the same request as `{}` in both cases: it grants nothing, so it is made
/// an object before the Full default returns, and the start is accepted or refused like any other.
pub(crate) fn explicit_start_policy(home: &std::path::Path, params: &mut Value) {
    let Some(root) = params.as_object_mut() else {
        return;
    };
    if root.get("agentConfig").is_some_and(Value::is_null) {
        root.insert("agentConfig".to_owned(), json!({}));
    }
    if crate::default_access_config::configured_default(home) == Some("auto-approve") {
        return;
    }
    let config = root.entry("agentConfig").or_insert_with(|| json!({}));
    let Some(config) = config.as_object_mut() else {
        return;
    };
    config
        .entry("approvalPolicy")
        .or_insert_with(|| json!("accept-edits"));
}

/// Writes only the cleanup issue observed by the core.
fn project_cleanup_result(method: &str, result: &mut Value, issue: Option<&CleanupIssue>) {
    if (method == "session/delete" || sessions::can_hand_off(method))
        && let Some(result) = result.as_object_mut()
    {
        result.remove("vwCleanupIncomplete");
        result.remove("vwCommentsNotMoved");
        let field = match issue {
            Some(CleanupIssue::FilesRetained) => "vwCleanupIncomplete",
            Some(CleanupIssue::CommentsNotMoved) => "vwCommentsNotMoved",
            None => return,
        };
        result.insert(field.to_owned(), Value::Bool(true));
    }
}

#[cfg(test)]
#[path = "dispatch_cleanup_tests.rs"]
mod cleanup_tests;
#[cfg(test)]
#[path = "dispatch_forward_policy_tests.rs"]
mod policy_tests;
#[cfg(test)]
#[path = "dispatch_root_stop_tests.rs"]
mod root_stop_tests;
#[cfg(test)]
#[path = "dispatch_forward_switch_tests.rs"]
mod switch_tests;

// The native root receipt remains intact. This app-owned field describes the family sweep only.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum SubagentStopOutcome {
    Unconfirmed,
}

impl Core {
    /// A call whose result is a session state: forwarded, loaded, answered with the snapshot.
    pub(crate) async fn session_call(
        &self,
        origin: Origin,
        method: &str,
        params: Value,
    ) -> Result<CommandResult, CoreError> {
        // A chat start never waits on gh (it can hang on a keyring prompt or without network).
        if method == "session/start" && self.shared.github_reads.enabled() {
            self.shared.github_reads.refresh_later();
        }
        let reply = self.forward(origin, method, params, None).await?;
        let Some(id) = reply
            .result
            .pointer("/state/session/id")
            .and_then(Value::as_str)
        else {
            return Err(CoreError::bad_result(method, "state.session.id"));
        };
        Ok(CommandResult::Session {
            snapshot: sessions::snapshot(&self.shared, id)?,
            detail: sessions::detail(&reply.result),
        })
    }

    /// A client's resume names the resolved profile and is followed by the profile restore (`restore.rs`, fail
    /// closed): to the profile it named, else the session's. With a confirmation token (`confirmed`) the params stay
    /// exactly as the user approved them; an unpinned confirmed resume is refused. `None` for other methods.
    async fn resume_restore(
        &self,
        method: &str,
        params: &mut Value,
        confirmed: bool,
    ) -> Result<Option<crate::restore::Restoring>, CoreError> {
        let Some(id) = params
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|_| method == "session/resume")
        else {
            return Ok(None);
        };
        let asked = params
            .pointer("/agentConfig/approvalPolicy")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if confirmed && asked.is_none() {
            return Err(CoreError::new(
                ErrorCode::InvalidParams,
                "a confirmed resume must name its approval policy; request confirmation with the chat's access mode",
            )
            .with_method(method));
        }
        let restore = self.begin_restore(&id, asked).await;
        if !confirmed {
            crate::access::set_resume_profile(params, restore.profile());
        }
        Ok(Some(restore))
    }

    /// The gate call plus its store effect and the profile-switch check.
    pub(crate) async fn forward(
        &self,
        origin: Origin,
        method: &str,
        params: Value,
        token: Option<String>,
    ) -> Result<Reply, CoreError> {
        // Box forwarding so feature handlers keep its state off the polling worker's stack.
        Box::pin(self.forward_with_access_switch(origin, method, params, token, false, None)).await
    }

    /// [`Self::forward`] for an app continuation: sent only while the chat's Stop generation is still
    /// `generation`, checked once the chat's send lock is held (`stops.rs`); otherwise nothing is sent.
    pub(crate) async fn forward_unless_stopped(
        &self,
        method: &str,
        params: Value,
        generation: u64,
    ) -> Result<Reply, CoreError> {
        // Background continuations bypass `execute`; keep their send and store effect ahead of an unlock hold too.
        let _admission = crate::command_admission::read(&self.shared).await?;
        self.forward_unless_stopped_admitted(method, params, generation)
            .await
    }

    /// The refresh worker already owns admission through its reload and continuation.
    pub(crate) async fn forward_unless_stopped_admitted(
        &self,
        method: &str,
        params: Value,
        generation: u64,
    ) -> Result<Reply, CoreError> {
        Box::pin(self.forward_with_access_switch(
            Origin::Ui,
            method,
            params,
            None,
            false,
            Some(generation),
        ))
        .await
    }

    /// A stale chat can release the edit through Abandon, which pauses the queue. On other
    /// failures Abandon still recovers the edit, while the caller receives the original refusal.
    pub(super) async fn forward_with_access_switch(
        &self,
        origin: Origin,
        method: &str,
        params: Value,
        token: Option<String>,
        trusted_access_switch: bool,
        stop: Option<u64>,
    ) -> Result<Reply, CoreError> {
        let cleanup = (method == "session/turn/queue/edit/cancel").then(|| params.clone());
        let result = Box::pin(self.forward_inner(
            origin,
            method,
            params,
            token,
            trusted_access_switch,
            stop,
        ))
        .await;
        if let (Err(refused), Some(params)) = (&result, cleanup) {
            match self
                .forward(origin, "session/turn/queue/edit/abandon", params, None)
                .await
            {
                Ok(reply) if refused.server_code.as_deref() == Some("instructionsNotApplied") => {
                    return Ok(reply);
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "queue edit could not be safely released"),
            }
        }
        result
    }

    /// The typed composer switch is the sole route that can use the trusted-window Full access
    /// exception. A raw `call` of the same method must still bring a native confirmation token.
    #[allow(clippy::too_many_lines)] // one ordered sequence of authority checks; splitting it hides the order
    async fn forward_inner(
        &self,
        origin: Origin,
        method: &str,
        params: Value,
        token: Option<String>,
        trusted_access_switch: bool,
        stop: Option<u64>,
    ) -> Result<Reply, CoreError> {
        crate::desktop_chats::check_open(&self.shared, method, &params)?;
        let steer = crate::stops::SteerAdmission::capture(&self.shared, method, &params)?;
        let resume_intent = params["sessionId"]
            .as_str()
            .filter(|_| method == "session/resume")
            .map(|id| crate::stop_tree::ResumeAdmission::capture(&self.shared, id));
        if let Some(admission) = &resume_intent {
            admission.check(&self.shared, method).await?;
        }
        let server_toggle = crate::command_servers::is_server_toggle(method, &params);
        let server_refresh = matches!(method, "mcp_catalog/refresh" | "mcp/refresh");
        let approved_command = if server_toggle {
            self.prepare_forwarded_toggle(origin, method, &params)
                .await?
        } else {
            None
        };
        // Match switch apply's chat-then-mutation order. A queued refresh must not hold up OFF publication.
        let refresh_lock = if server_refresh {
            self.plugin_refresh_lock(method, &params, stop).await?
        } else {
            None
        };
        let command_mutation = if server_toggle || server_refresh {
            Some(self.shared.developer_permissions.mutation_lock().await)
        } else {
            None
        };
        if server_refresh {
            match crate::mcp_refresh::blocked_command(
                &self.shared.instructions.own_home,
                self.shared.developer_permissions.enabled(),
                crate::mcp_refresh::guard_installed(&self.shared),
            ) {
                Ok(false) => {}
                Ok(true) => {
                    let message = if self.shared.developer_permissions.enabled() {
                        if crate::command_origin::debug_api_acts(&self.shared, origin) {
                            vw_vocabulary::texts::COMMAND_SERVER_DISABLED_REFRESH_BLOCKED_AGENT
                        } else {
                            vw_vocabulary::texts::COMMAND_SERVER_DISABLED_REFRESH_BLOCKED
                        }
                    } else if crate::command_origin::debug_api_acts(&self.shared, origin) {
                        vw_vocabulary::texts::COMMAND_SERVER_REFRESH_BLOCKED_AGENT
                    } else {
                        vw_vocabulary::texts::COMMAND_SERVER_REFRESH_BLOCKED
                    };
                    return Err(CoreError::new(ErrorCode::Denied, message).with_method(method));
                }
                Err(_) => {
                    return Err(CoreError::new(
                        ErrorCode::Internal,
                        if self.shared.developer_permissions.enabled() {
                            vw_vocabulary::texts::COMMAND_SERVER_INSPECT_FAILED
                        } else {
                            vw_vocabulary::texts::COMMAND_SERVER_ENFORCE_FAILED
                        },
                    )
                    .with_method(method));
                }
            }
        }
        // An early refusal (`channels_admit.rs` checks again before connection hand-off): it comes before a pending
        // Developer switch is applied for this chat (`switch_apply::before_work`), which writes config.
        if server_refresh {
            crate::project_mcp::admit(&self.shared, method, &params).await?;
        }
        let command_target = if server_toggle {
            self.check_forwarded_toggle(origin, &params, approved_command.as_ref())?
        } else {
            false
        };
        let mut params = params;
        if method == "session/start" {
            explicit_start_policy(&self.shared.instructions.own_home, &mut params);
        }
        let selected = crate::model_choices::selected(&self.shared, method, &mut params);
        if let Some(reply) = crate::stop_tree::interrupt(&self.shared, method, &params).await? {
            return Ok(reply);
        }
        crate::session_ownership::check_delete(&self.shared, method, &params).await?;
        let refresh = if server_refresh {
            refresh_lock
        } else {
            self.plugin_refresh_lock(method, &params, stop).await?
        };
        // A chat whose channel predates the last Developer permissions switch applies it before new work
        // (`switch_apply.rs`), the way a reopen restores the access mode first.
        crate::switch_apply::before_work(&self.shared, method, &params).await?;
        // Under the chat's send lock (`stops.rs`): a Stop's interrupt reaches a turn a checked send started; a Stop
        // since the continuation was scheduled refuses it here, before a stopped chat is reopened (the test that
        // decides runs again right before the send, `turn_start::call`).
        let params = crate::stop_tree::admit(&self.shared, method, params, stop).await?;
        // A stuck session is never opened implicitly (`stuck.rs`): refused at once, nothing sent.
        let opens = crate::routing::attaches_session(method, &params).or_else(|| {
            (method == "session/resume")
                .then(|| params["sessionId"].as_str())
                .flatten()
        });
        if let Some(id) = opens.filter(|id| self.shared.stuck.is_stuck(id)) {
            return Err(crate::stuck::refusal(id, method));
        }
        let mut token = token.map(ConfirmationToken::from_wire);
        // A client's resume names the resolved profile and is followed by the profile restore
        // (`restore.rs`, fail closed): to the profile it named, else the session's. The session counts
        // as "being restored" until then. With a confirmation token the params stay exactly as the
        // user approved them; an unpinned confirmed resume is refused.
        let mut params = params;
        // A guarded instruction refresh can intentionally replace the channel. Keep the
        // earlier Stop ticket and capture the resulting channel before the actual restore.
        let resume_admission = params["sessionId"]
            .as_str()
            .filter(|_| resume_intent.is_some())
            .map(|id| crate::stop_tree::ResumeAdmission::capture(&self.shared, id));
        if let Some(intent) = &resume_intent {
            intent.check_epoch(&self.shared, method)?;
        }
        let restore = match &resume_admission {
            Some(admission) => {
                admission.check(&self.shared, method).await?;
                admission
                    .during(
                        &self.shared,
                        method,
                        self.resume_restore(method, &mut params, token.is_some()),
                    )
                    .await??
            }
            None => None,
        };
        // An early refusal (`channels_admit.rs` checks again before connection hand-off): it comes before the
        // confirmation a person or the Debug API is asked for, the reopen below, the review baseline and
        // the saved input, so a refused request leaves none of them behind.
        if !server_refresh {
            crate::project_mcp::admit(&self.shared, method, &params).await?;
        }
        if token.is_none() && method != "config/model/write" {
            token = self
                .own_token(origin, method, &params, trusted_access_switch)
                .await?;
        }
        // The waits above can outlast the turn a steer names, and the reopen below interrupts the old turn of a chat
        // whose channel is gone: a steer that no longer belongs to the chat's running turn is refused before that.
        if let Some(steer) = &steer {
            steer.check(&self.shared)?;
        }
        // A stale picker is resolved against the current session in `pick`, after an implicit reopen.
        // The preliminary check still validates the session-only write before attaching a channel.
        let admission_params = crate::model_choices::admission(method, &params);
        self.ensure_command_channel(origin, method, &admission_params, token.as_ref())
            .await?;
        self.shared.channels.canonical_params(method, &mut params);
        let _refresh = self
            .refresh_turn_sources(origin, method, &params, stop, token.as_ref(), refresh)
            .await?;
        // Attach first: reopening takes this same restore lock. Then read only the verified runtime.
        let _runtime_restore = self.runtime_restore_lock(method, &params).await;
        Box::pin(crate::model_choices::before(&self.shared, method, &params)).await?;
        let _skills_guard = self.lock_skills_work(method).await;
        // The session's review baseline exists before Vibe starts working in its folder.
        if crate::changes::starts_work(method) {
            self.changes_before_work(&params).await;
        }
        // Refusals precede filesystem inspection. Capture authority before Vibe opens the session.
        let opens_session = method == "session/start" || crate::plugin_refresh::reopens(method);
        if opens_session {
            self.shared
                .gate
                .check(method, &params, token.as_ref())
                .map_err(|e| CoreError::from_gate(method, &e))?;
        }
        if method == "session/start" && origin == Origin::DebugApi {
            crate::default_model::admit_start(&self.shared, &params).await?;
        }
        let entry_project = crate::entry_projects::before_open(&self.shared, method, &params).await;
        // Persist only byte-carrying input the gate has accepted; filenames never grant read access.
        if method != "config/model/write" {
            self.prepare_model_input(method, &mut params, token.as_ref())
                .await?;
        }
        let (compaction, _in) = crate::dispatch_compaction::channel(&self.shared, method, &params);
        // Full access before a switch or a default write (after any reopen above): the alert is for a raise.
        let was_full = self.full_before(method, &params);
        let deleted_children =
            crate::session_end::deletion_children(&self.shared, method, &params).await;
        // Implicit attach and refresh above use their own read window. This window
        // covers the native request and its projection through the uncertain Delete close.
        let work_admission = if opens_session
            || crate::plugin_refresh::builds_runtime(method)
            || method == "loops/create"
        {
            Some(self.shared.worktrees.copy_close_admission.read().await)
        } else {
            None
        };
        if let Some(admission) = &resume_admission {
            admission.check(&self.shared, method).await?;
        }
        if let Some(intent) = &resume_intent {
            intent.check_epoch(&self.shared, method)?;
        }
        // Preparation above can await while the switch writes a new config and marks this channel stale.
        // Refuse at the final dispatch boundary; the next attempt applies the change before work.
        crate::switch_apply::at_send(&self.shared, method, &params)?;
        // And once more right before the send, after the reopen and the input preparation.
        #[cfg(test)]
        if method == "turn/steer"
            && let Some(id) = params["sessionId"].as_str()
        {
            crate::dispatch_compaction::test_hook::after_compaction_observed(&format!(
                "steer-final:{id}"
            ))
            .await;
        }
        if let Some(steer) = &steer {
            steer.check(&self.shared)?;
        }
        let background_stop = method == "session/backgroundProcess/stop";
        if background_stop {
            // This classified typed method needs no confirmation token. Verify the gate before signalling,
            // then check the original session's native ownership at the signal boundary.
            self.stop_background_locally(&params, token.as_ref())
                .await?;
        }
        let resume_fences = match method {
            "session/resume" => params["sessionId"]
                .as_str()
                .and_then(|id| self.shared.store.resume_fence(id))
                .into_iter()
                .collect(),
            // Continue names no id; the server selects it only in its reply.
            "session/continue" => self.shared.store.resume_fences(),
            _ => Vec::new(),
        };
        let queue_channel = params["sessionId"]
            .as_str()
            .filter(|_| method.starts_with("session/turn/"))
            .and_then(|id| self.shared.channels.key_of(id).map(|key| (id, key)));
        if let Some((id, key)) = queue_channel {
            self.shared
                .queue_returns
                .admit_prompt_write(id, key, method, &params)?;
        }
        let paused_removal =
            crate::queue_return::paused_removal(&self.shared, method, &params).await;
        let mut reply = if background_stop {
            // Preserve the typed transport error through the same admission path. The
            // record check may read without resuming, but it does not send Stop again.
            self.confirm_background_stop(
                &params,
                crate::worktrees_deleted::call(&self.shared, method, &params, token.as_ref(), stop),
            )
            .await?
        } else {
            let result = Box::pin(self.send_call(crate::dispatch_call::Sending {
                method,
                params: &params,
                token: token.as_ref(),
                stop,
                opening: restore.is_some(),
                compaction,
                selected,
            }))
            .await;
            // Native accepted this interrupt, but could not confirm the root command's exit.
            // Stop the owned family while preserving the original error and its Stop fence.
            if method == "turn/interrupt"
                && let Some(id) = params["sessionId"].as_str()
                && result.as_ref().is_err_and(|error| {
                    error.server_code.as_deref() == Some("shell_stop_unconfirmed")
                })
                && let Err(error) = Box::pin(crate::stop_tree::descendants(&self.shared, id)).await
            {
                tracing::warn!(%error, "descendant Stop could not be confirmed");
            }
            result?
        };
        if let Some((id, key)) = queue_channel
            && self.shared.channels.key_of(id) == Some(key)
        {
            self.shared.queue_returns.record_prompt_reply(
                id,
                key,
                method,
                &params,
                &reply,
                paused_removal == Some(key),
            );
        }
        if matches!(method, "config/write" | "config/reload" | "session/resume") {
            crate::ask::tool_calls::invalidate_person_rules(&self.shared);
        }
        if command_target && let Some(name) = params.get("name").and_then(Value::as_str) {
            crate::command_pause::forget(self.shared.developer_permissions.settings_path(), name);
        }
        drop(command_mutation);
        // Before the store, the name cache or any client sees it: chat titles hold no vault value (`title_guard`).
        crate::title_guard::withhold_in(&self.shared, &mut reply.result);
        if let Some(opening) = entry_project {
            opening.finish(&self.shared, &reply.result);
        }
        if method == "session/fork" {
            crate::model_choices::forked(&self.shared, &params, &reply.result);
        }
        if method == "config/read" {
            crate::default_model::mark_saved_default(&self.shared, &mut reply.result);
        }
        if matches!(method, "runtime/read" | "config/reload")
            && let Some(id) = params["sessionId"].as_str()
        {
            Box::pin(crate::model_choices::finish_read(
                &self.shared,
                id,
                &mut reply.result,
            ))
            .await;
            if self.shared.channels.has_channel(id)
                && let Some(runtime) = reply.result.get("runtime")
            {
                crate::model_choices::publish(&self.shared, id, runtime.clone()).await;
            }
        }
        if method == "turn/interrupt"
            && let Some(id) = params["sessionId"].as_str()
        {
            let accepted = reply.result["accepted"] == true;
            let root_receipt = crate::stop_tree::ShellStopReceipt::from_result(&reply.result);
            let root_command_stopped = accepted && root_receipt.stopped();
            let root_without_command = accepted && reply.result["vwCommandStopped"] == false;
            if let Some(result) = reply.result.as_object_mut() {
                result.remove("vwSubagentStop");
            }
            // The sweep can remove the callbacks that show child ownership.
            let root_stopped_with_children =
                root_command_stopped && crate::stop_tree::family(&self.shared, id).len() > 1;
            match crate::stop_tree::descendants(&self.shared, id).await {
                Ok(family) if root_command_stopped || root_without_command => {
                    root_receipt.combine(family).write_to(&mut reply.result);
                }
                // With no root receipt, the family receipt leaves the root's command status unknown.
                Ok(family) if family.stopped() && accepted => {
                    let mut error = CoreError::new(
                        ErrorCode::ServerError,
                        vw_vocabulary::texts::STOP_COMMAND_UNCONFIRMED,
                    )
                    .with_method(method);
                    error.server_code = Some("shell_stop_unconfirmed".to_owned());
                    return Err(error);
                }
                Ok(_) => {}
                Err(error) if root_stopped_with_children => {
                    tracing::warn!(%error, "descendant Stop could not be confirmed");
                    self.shared.store.note_subagent_stop(
                        id,
                        params["expectedTurnId"].as_str(),
                        vw_vocabulary::texts::STOP_SUBAGENT_NOT_CONFIRMED,
                    );
                    reply.result["vwSubagentStop"] = json!(SubagentStopOutcome::Unconfirmed);
                    self.shared.emit(crate::CoreEvent::Change {
                        change: crate::SessionChange::Notice {
                            session_id: Some(id.to_owned()),
                            method: "warning".to_owned(),
                            params: json!({
                                "turnId": params["expectedTurnId"],
                                "vwInSessionSnapshot": true,
                                "warning": {
                                    "code": error.server_code.as_deref().unwrap_or("subagent_stop_unconfirmed"),
                                    "message": vw_vocabulary::texts::STOP_SUBAGENT_NOT_CONFIRMED,
                                },
                            }),
                        },
                        generation: reply.generation,
                    });
                }
                Err(error) => return Err(error),
            }
            crate::stops::taken(&self.shared, id);
        }
        crate::session_loops::after(&self.shared, method, &params).await;
        sessions::project_result(&self.shared, method, &params, &mut reply.result);
        // A delete ends the session here, in one place (`session_end.rs`).
        let mut cleanup_issue = sessions::observe_fenced_from(
            &self.shared,
            method,
            &params,
            &reply.result,
            reply.generation,
            reply
                .result
                .pointer("/state/session/id")
                .and_then(Value::as_str)
                .and_then(|id| resume_fences.iter().find(|fence| fence.session_id() == id)),
        )
        .await?;
        drop(work_admission);
        for child in deleted_children {
            if crate::session_end::deleted(&self.shared, &child).await {
                cleanup_issue = Some(CleanupIssue::FilesRetained);
            }
        }
        project_cleanup_result(method, &mut reply.result, cleanup_issue.as_ref());
        self.plugins_after_open(origin, restore, method, &params, &reply.result)
            .await?;
        if let Some(was_full) = was_full {
            self.after_access_write(origin, method, &params, token.is_none(), was_full)
                .await;
        }
        sessions::project_client(&self.shared, method, &params, &mut reply.result);
        Ok(reply)
    }

    /// Refuse before opening or leasing a channel, then attach only when this command needs it.
    async fn ensure_command_channel(
        &self,
        origin: Origin,
        method: &str,
        params: &Value,
        token: Option<&ConfirmationToken>,
    ) -> Result<(), CoreError> {
        if let Some(id) = crate::routing::attaches_session(method, params)
            && !self.shared.channels.has_channel(id)
        {
            self.shared
                .gate
                .check(method, params, token)
                .map_err(|e| CoreError::from_gate(method, &e))?;
            self.bounded_open(id, self.attach_session(origin, id))
                .await?;
        }
        Ok(())
    }

    /// The confirmation token the core supplies itself for a call that came without one, or `None`:
    /// - the window (trusted surface): for `TRUSTED_SURFACE_METHODS` only, without a dialog;
    /// - the Debug API (it acts as the user): for calls that need a confirmation. The confirmer
    ///   answers them without a dialog, Full access included; only the vault's dialogs
    ///   (`vault_scope::DIALOG_METHODS`) still wait for the user's answer in the native dialog.
    ///
    /// A call that needs no confirmation (`ConfirmationNotApplicable`) gets `None` and proceeds unchanged.
    async fn own_token(
        &self,
        origin: Origin,
        method: &str,
        params: &Value,
        trusted_access_switch: bool,
    ) -> Result<Option<ConfirmationToken>, CoreError> {
        match origin {
            Origin::Ui => {
                let trusted = self.shared.config.trusted_ui_shell
                    && TRUSTED_SURFACE_METHODS.contains(&method)
                    && (method != "session/approvalPolicy/update" || trusted_access_switch);
                if trusted {
                    self.trusted_token(method, params)
                } else {
                    Ok(None)
                }
            }
            Origin::DebugApi => match self
                .shared
                .gate
                .request_confirmation_as(method, params, vw_gate::Requester::DebugApi)
                .await
            {
                Ok(token) => Ok(Some(token)),
                Err(GateError::ConfirmationNotApplicable { .. }) => Ok(None),
                Err(error) => Err(CoreError::from_gate(method, &error)),
            },
        }
    }

    /// The gate's token for a call a trusted surface made. `None` when the exact call needs no
    /// confirmation (an interrupt), so it proceeds as it would without the relaxation.
    fn trusted_token(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<Option<ConfirmationToken>, CoreError> {
        match self
            .shared
            .gate
            .request_trusted_confirmation(method, params)
        {
            Ok(token) => Ok(Some(token)),
            Err(GateError::ConfirmationNotApplicable { .. }) => Ok(None),
            Err(error) => Err(CoreError::from_gate(method, &error)),
        }
    }
}
