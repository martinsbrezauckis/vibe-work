//! Mutation admission for foreign sessions, before dialogs, callbacks or local side effects.
//! Depends on the typed command and lease holder; execute holds a temporary claim through the command.
//! Unknown session operations default to mutations; reading a held session never acquires its lease.

use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

use crate::command::Command;
use crate::core::Core;
use crate::error::{CoreError, ErrorCode};
use crate::session_lease::Lease;

fn readonly(command: &Command, wire: &Value) -> bool {
    match command {
        Command::Files { request } => {
            !matches!(request, crate::files_view::FilesRequest::Write { .. })
        }
        Command::Processes { request } => {
            matches!(request, crate::ProcessesRequest::Output { .. })
        }
        // The prompt history names its chat only to keep temporary chats out of the shared file; it changes no chat.
        // A pause holds this app's own waiting browser calls; it sends nothing to Vibe and changes no chat either.
        Command::ReadSession { .. }
        | Command::DismissSubagentStopNotice { .. }
        | Command::ConsumeRelayErrorReceipt { .. }
        | Command::RefreshSession { .. }
        | Command::ViewSession { .. }
        | Command::CancelReopen { .. }
        | Command::PromptHistory { .. }
        | Command::PausedTools { .. } => true,
        Command::Call { method, .. } => {
            method.ends_with("/read") || method.ends_with("/list") || method.ends_with("/subscribe")
        }
        _ => matches!(
            wire.pointer("/request/op").and_then(Value::as_str),
            Some(
                "read"
                    | "list"
                    | "holder"
                    | "excerpt"
                    | "export"
                    | "inspect"
                    | "status"
                    | "overview"
                    | "readFile"
                    | "diff"
                    | "snapshot"
                    | "tree"
                    | "branches"
                    | "log"
            )
        ),
    }
}

impl Core {
    /// Explicit chat starts, sends and retries need a usable generation. Wait before command
    /// admission, so an unlock restart can still take its exclusive hold. The
    /// normal holder inventory check remains mandatory once a recovery command is admitted.
    pub(crate) async fn wait_chat_server_ready(
        &self,
        command: &Command,
        after: Option<u64>,
    ) -> Result<Option<u64>, CoreError> {
        let id = match command {
            Command::StartSession { .. } => None,
            Command::StartTurn { session_id, .. } if !self.shared.stuck.is_stuck(session_id) => {
                Some(session_id.as_str())
            }
            Command::RetryReopen { session_id } | Command::ContinueInNewSession { session_id } => {
                Some(session_id.as_str())
            }
            Command::Call { method, params, .. } if crate::changes::starts_work(method) => {
                let Some(id) = params.get("sessionId").and_then(Value::as_str) else {
                    return Ok(None);
                };
                Some(id)
            }
            _ => return Ok(None),
        };
        if id.is_some_and(str::is_empty) {
            return Ok(None);
        }
        // Only an explicit start/send/retry renews a failed budget. The same monitor and launch
        // checks handle recovery, and simultaneous chats wait for that one fresh generation.
        let _ = self.shared.supervisor.retry_failed();
        let mut states = self.shared.supervisor.state();
        if matches!(
            *states.borrow(),
            vw_supervisor::SupervisorState::WaitingForVault
        ) {
            return Err(CoreError::new(
                ErrorCode::ServerUnavailable,
                crate::view::VIBE_WAITING_FOR_VAULT,
            ));
        }
        let cached_recovery = matches!(command, Command::StartTurn { .. })
            || matches!(
                command,
                Command::RetryReopen { .. } | Command::ContinueInNewSession { .. }
            ) && id.is_some_and(|id| self.shared.stuck.is_stuck(id));
        if !cached_recovery
            && !matches!(
                *states.borrow(),
                vw_supervisor::SupervisorState::Starting
                    | vw_supervisor::SupervisorState::Restarting { .. }
            )
        {
            // Ordinary dispatch owns local refusals, paused tools and controlled-restart
            // admission. Only a pending launch adds a wait for these message routes.
            return Ok(None);
        }
        // An attached live channel already owns this chat, so its send does not need a new
        // server generation or an external holder inventory. This also lets local model and
        // access checks answer before any attempt to open another channel.
        if matches!(command, Command::StartTurn { .. })
            && id.is_some_and(|id| self.shared.channels.has_channel(id))
        {
            return Ok(None);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            match states.borrow_and_update().clone() {
                vw_supervisor::SupervisorState::Ready { generation, .. } => {
                    if after.is_none_or(|previous| generation > previous)
                        && self
                            .shared
                            .supervisor
                            .current()
                            .is_some_and(|conn| conn.death().is_none())
                    {
                        return Ok(Some(generation));
                    }
                }
                vw_supervisor::SupervisorState::Stopped { .. }
                | vw_supervisor::SupervisorState::Failed { .. }
                | vw_supervisor::SupervisorState::NotInstalled { .. } => {
                    // No relaunch is pending. Let ordinary dispatch count the person's message
                    // and apply local refusals; a cached chat still fails closed at its normal
                    // holder check if there is no usable server.
                    if matches!(
                        command,
                        Command::StartTurn { .. }
                            | Command::StartSession { .. }
                            | Command::Call { .. }
                    ) {
                        return Ok(None);
                    }
                    return Err(CoreError::new(
                        ErrorCode::ServerUnavailable,
                        "Vibe is not running",
                    ));
                }
                _ => {}
            }
            if !matches!(
                tokio::time::timeout_at(deadline, states.changed()).await,
                Ok(Ok(()))
            ) {
                return Err(CoreError::new(
                    ErrorCode::Timeout,
                    "Vibe is still restarting. Try again when it is ready.",
                ));
            }
        }
    }

    pub(crate) async fn session_change_lease(
        &self,
        command: &Command,
    ) -> Result<Option<Arc<Lease>>, CoreError> {
        let wire = serde_json::to_value(command)
            .map_err(|error| CoreError::new(ErrorCode::Internal, error.to_string()))?;
        if readonly(command, &wire) {
            return Ok(None);
        }
        let scope = wire
            .get("params")
            .or_else(|| wire.get("request"))
            .unwrap_or(&wire);
        let terminal = scope
            .get("terminalId")
            .and_then(Value::as_str)
            .and_then(|id| {
                self.shared
                    .terminals
                    .info(&vw_terminal::TerminalId::new(id.to_owned()))
                    .ok()
            })
            .map(|info| info.session_id);
        let Some(id) = scope
            .get("sessionId")
            .or_else(|| scope.get("sourceSessionId"))
            .and_then(Value::as_str)
            .or(terminal.as_deref())
        else {
            return Ok(None);
        };
        if id.is_empty() {
            return Ok(None);
        }
        // Preview requests also accept a page key in sessionId. Ownership belongs to its chat.
        let preview_owner = if matches!(command, Command::Preview { .. }) {
            self.shared
                .preview
                .as_ref()
                .and_then(|hub| hub.service.owner_session_id(id))
        } else {
            None
        };
        let id = preview_owner.as_deref().unwrap_or(id);
        // The Settings sign-in page is no Vibe session; only its own account commands reach it.
        if id == crate::browser_accounts::ACCOUNT_PAGE {
            return Err(crate::browser_accounts::user_only());
        }
        // The New chat screen's owner and a folder's own key (`files-workspace:<folder>`: the Files tab and its Commit
        // dialog before any chat) are not Vibe sessions: there is no lease to hold and nothing to ask Vibe.
        // Vibe's `session/read` refuses these folder keys as invalid session ids.
        if crate::new_chat::is_draft(&self.shared, id) || id.starts_with(crate::explorer::WORKSPACE)
        {
            return Ok(None);
        }
        // An already stuck chat has no implicit reopen to admit. Decide that refusal before
        // asking a restarting server for its holder inventory; an explicit retry still takes
        // the ordinary holder check before it can reopen anything.
        if self.shared.stuck.is_stuck(id) {
            let planned = crate::plan::plan(command.clone());
            let opens = match &planned {
                crate::plan::Planned::Session { method, params } => {
                    (crate::routing::attaches_session(method, params) == Some(id)
                        || *method == "session/resume" && params["sessionId"].as_str() == Some(id))
                    .then_some(*method)
                }
                crate::plan::Planned::Forward { method, params, .. } => {
                    (crate::routing::attaches_session(method, params) == Some(id)
                        || method == "session/resume" && params["sessionId"].as_str() == Some(id))
                    .then_some(method.as_str())
                }
                crate::plan::Planned::Local(_) => None,
            };
            if let Some(method) = opens {
                return Err(crate::stuck::refusal(id, method));
            }
        }
        let deleting = matches!(command,
            Command::Call { method, .. } | Command::RequestConfirmation { method, .. }
                if method == "session/delete");
        // A damaged store must still reach its Delete dialog and Vibe's own delete. Keep the app lease;
        // Vibe remains responsible for refusing a genuinely held session. Other mutations still fail closed.
        let holder = match self.session_holder(id).await {
            Err(error) if deleting && error.server_code.as_deref() == Some("internal_error") => {
                None
            }
            result => result?,
        };
        if let Some(pid) = holder {
            return Err(crate::session_holder::held_refusal(pid));
        }
        self.claim_session(id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::Origin;
    use serde_json::json;

    #[test]
    fn only_a_process_output_request_skips_the_chat_mutation_lease() {
        use crate::ProcessesRequest;

        let chat = "chat".to_owned();
        let process = "vibe:process".to_owned();
        for request in [
            ProcessesRequest::Output {
                session_id: chat.clone(),
                id: process.clone(),
            },
            ProcessesRequest::Session {
                session_id: chat.clone(),
            },
            ProcessesRequest::StopSession {
                session_id: chat.clone(),
                id: process.clone(),
            },
            ProcessesRequest::AfterDelete { session_id: chat },
            ProcessesRequest::Stop { id: process },
            ProcessesRequest::LeftRunning {},
        ] {
            // Exhaustive so a new process operation has to be considered explicitly.
            let expected = match request {
                ProcessesRequest::Output { .. } => true,
                ProcessesRequest::Session { .. }
                | ProcessesRequest::StopSession { .. }
                | ProcessesRequest::AfterDelete { .. }
                | ProcessesRequest::Stop { .. }
                | ProcessesRequest::LeftRunning {} => false,
            };
            let command = Command::Processes { request };
            let wire = serde_json::to_value(&command).unwrap();
            assert_eq!(readonly(&command, &wire), expected, "{wire}");
        }
    }

    #[tokio::test]
    async fn a_stale_tail_cannot_make_output_from_a_deleted_chat_readable() {
        let fixture = crate::feature_test_core::Fixture::new().await;
        let core = &fixture.core;
        let _ = core
            .shared
            .store
            .load(
                json!({"session":{"id":"owner","cwd":fixture.root,"status":{"type":"idle"}},
                "entries":[],"turns":[],
                "backgroundProcesses":[{"processId":"proc","status":"completed"}]}),
                vw_session::LoadKind::New,
            )
            .unwrap();
        let request = || Command::Processes {
            request: crate::ProcessesRequest::Output {
                session_id: "owner".into(),
                id: "vibe:proc".into(),
            },
        };
        core.procmon().note_output("owner", "proc", "cached text");
        let before = core.execute(Origin::Ui, request()).await.unwrap();
        assert!(matches!(before, crate::CommandResult::Processes {
            result: crate::ProcessesResult::Output { available: true, text, .. }
        } if text == "cached text"));
        crate::session_end::deleted(&core.shared, "owner").await;
        // A monitor read that was already in flight can finish after the chat ends.
        core.procmon().note_output("owner", "proc", "late text");
        let after = core.execute(Origin::Ui, request()).await.unwrap_err();
        fixture.finish().await;
        assert_eq!(after.code, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn a_known_stuck_send_keeps_its_recovery_refusal_while_vibe_is_down() {
        let core = crate::offline_core::start("known-stuck-without-server").await;
        core.shared.stuck.mark("stored-chat");
        let error = core
            .execute(
                Origin::Ui,
                Command::StartTurn {
                    session_id: "stored-chat".to_owned(),
                    message: vec![json!({"type": "text", "text": "continue"})],
                    client_user_message_id: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::SessionStuck);
        core.shutdown().await;
    }
}
