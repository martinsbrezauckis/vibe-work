//! The processes panel: one session's processes, their latest output, and Stop. The window also
//! shows a "Left running" list; this module serves the session part.
//!
//! Three kinds. A server the person started in the session's Terminal tab (`terminal`: a listening process in a
//! terminal shell's tree, named by its executable, never its arguments; the output is in the Terminal tab; the
//! person's Stop here stops it). Vibe's own background processes (session state `backgroundProcesses`; output through
//! `session/backgroundProcess/output` with `fromEnd`; Stop through `session/backgroundProcess/stop`, which since Vibe
//! 2.26.1 also stops what they started) end with Vibe or the session's channel; the processes the agent
//! started through Vibe Work's `process_start` keep running until stopped (output from their log; Stop
//! through the monitor's proven stop).
//!
//! Depends on: the gate (Vibe calls), `agent_tools::panel`, `processes` (blocking, `stop_process_for_user`),
//! base64. Called by: `left_running` (`processes` command ops `session`, `output`, `stopSession`).
//! Invariants: an id names a process of THIS session, or an explicitly labelled live Vibe process of a predecessor.
//! The predecessor remains its original owner; an ancestor Stop is person-only, separately confirmed and proven
//! against that original owner by the monitor. A continuing chat's agent gains no predecessor authority. A predecessor
//! that is not open (cleared, closed or deleted) is never reopened for its Vibe record: the monitor's proof that the
//! exact process ended confirms the Stop, and only an open original's Vibe answer can leave it unconfirmed.

use std::future::Future;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};
use vw_gate::{Confirmer, GateError, Reply};
use vw_procmon::{ProcessRef, StartToken};

use crate::core::Core;
use crate::error::{CoreError, ErrorCode};
use crate::left_running_view::{ProcessesResult, SessionProcessView};
use crate::processes::blocking;

/// Bytes of a Vibe background process's output read for the panel.
const VIBE_TAIL: u64 = 16_000;

fn not_here() -> CoreError {
    CoreError::new(
        ErrorCode::NotFound,
        "that process is not one of this chat's (it may have ended)",
    )
}

const BACKGROUND_STOP: &str = "session/backgroundProcess/stop";

fn ownership_unconfirmed() -> CoreError {
    CoreError::new(
        ErrorCode::Denied,
        "Vibe Work cannot confirm this process still belongs to this chat, so it was not stopped.",
    )
    .with_method(BACKGROUND_STOP)
}

pub(crate) fn stop_record_unconfirmed() -> CoreError {
    CoreError::new(
        ErrorCode::ServerError,
        "The process has stopped, but Vibe could not confirm its own record.",
    )
    .with_method(BACKGROUND_STOP)
}

/// A successful native response must name the intended process and report a terminal state.
pub(crate) fn stop_record_confirmed(result: &Value, params: &Value) -> bool {
    let Some(process_id) = params["processId"].as_str().filter(|id| !id.is_empty()) else {
        return false;
    };
    result["processId"].as_str() == Some(process_id)
        && matches!(
            result["status"].as_str(),
            Some("stopped" | "completed" | "failed" | "orphaned")
        )
}

fn stop_record_pending(error: &GateError, params: &Value) -> bool {
    let GateError::Transport(vw_rpc::RpcError::Remote { method, error }) = error else {
        return false;
    };
    let Some(process_id) = params["processId"].as_str().filter(|id| !id.is_empty()) else {
        return false;
    };
    method == BACKGROUND_STOP
        && error.code == vw_protocol::ProtocolErrorCode::InternalError
        && error.data.as_option().is_some_and(|data| {
            data["harnessCode"].as_str() == Some("process_unavailable")
                && data.pointer("/details/process_id").and_then(Value::as_str) == Some(process_id)
        })
}

/// Why Vibe's answer to a Stop did not confirm its own record. The person always reads the one sentence of
/// [`stop_record_unconfirmed`]; this is the line for the log.
fn unconfirmed_cause(answer: &Result<Reply, GateError>, params: &Value) -> String {
    match answer {
        Ok(reply) if stop_record_confirmed(&reply.result, params) => "confirmed".to_owned(),
        Ok(reply) if reply.result["processId"].as_str() != params["processId"].as_str() => {
            "Vibe answered for another process".to_owned()
        }
        Ok(reply) => format!(
            "Vibe reported status {} for the process",
            reply.result["status"]
        ),
        Err(error) => format!("Vibe's Stop failed: {error}"),
    }
}

/// The error for a Stop whose Vibe record is not confirmed, with its cause in the log.
fn not_confirmed(cause: &str, params: &Value) -> CoreError {
    tracing::warn!(
        session = %params["sessionId"],
        process = %params["processId"],
        cause,
        "The process has stopped, but Vibe's record of it was not confirmed"
    );
    stop_record_unconfirmed()
}

/// The record of a Stop for a chat that is not open: the shape of an open chat's confirmed record, taken from the
/// monitor's proof that the process ended and never from a call to Vibe. `None` without a process id.
fn detached_stop_record(params: &Value) -> Option<Value> {
    let process_id = params["processId"].as_str().filter(|id| !id.is_empty())?;
    let record = json!({"processId": process_id, "status": "stopped"});
    stop_record_confirmed(&record, params).then_some(record)
}

fn terminal_stop_record(state: &Value, params: &Value) -> Option<Value> {
    let session_id = params["sessionId"].as_str().filter(|id| !id.is_empty())?;
    if state.pointer("/session/id").and_then(Value::as_str) != Some(session_id) {
        return None;
    }
    let record = state["backgroundProcesses"]
        .as_array()?
        .iter()
        .find(|record| stop_record_confirmed(record, params))?;
    let mut result = json!({"processId":record["processId"], "status":record["status"]});
    if let Some(code) = record.get("exitCode") {
        if !code.is_null() && code.as_i64().is_none() {
            return None;
        }
        result["exitCode"] = code.clone();
    }
    Some(result)
}

fn earlier_id(owner: &str, id: &str) -> String {
    let codec = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    format!("vibe-earlier:{}:{}", codec.encode(owner), codec.encode(id))
}

fn parse_earlier(id: &str) -> Option<(String, String)> {
    let (owner, process) = id.strip_prefix("vibe-earlier:")?.split_once(':')?;
    let codec = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    Some((
        String::from_utf8(codec.decode(owner).ok()?).ok()?,
        String::from_utf8(codec.decode(process).ok()?).ok()?,
    ))
}

fn started_id(process: ProcessRef) -> String {
    format!("started:{}-{}", process.pid, process.start.0)
}

fn terminal_id(process: ProcessRef) -> String {
    format!("terminal:{}-{}", process.pid, process.start.0)
}

fn parse_started(id: &str) -> Option<ProcessRef> {
    parse_ref(id.strip_prefix("started:")?)
}

fn parse_ref(id: &str) -> Option<ProcessRef> {
    let (pid, start) = id.split_once('-')?;
    Some(ProcessRef {
        pid: pid.parse().ok()?,
        start: StartToken(start.parse().ok()?),
    })
}

impl Core {
    /// Shared admission and native signal boundary for panel and direct Stop. The gate checks the
    /// typed, unconfirmed Vibe method first; `ProcMon` then proves the original owner and exact identity.
    pub(crate) async fn stop_background_locally(
        &self,
        params: &Value,
        token: Option<&vw_gate::ConfirmationToken>,
    ) -> Result<(), CoreError> {
        self.stop_background_locally_expected(params, token, None)
            .await
    }

    async fn stop_background_locally_expected(
        &self,
        params: &Value,
        token: Option<&vw_gate::ConfirmationToken>,
        expected: Option<ProcessRef>,
    ) -> Result<(), CoreError> {
        self.shared
            .gate
            .check(BACKGROUND_STOP, params, token)
            .map_err(|e| CoreError::from_gate(BACKGROUND_STOP, &e))?;
        let (Some(session), Some(id)) =
            (params["sessionId"].as_str(), params["processId"].as_str())
        else {
            return Err(ownership_unconfirmed());
        };
        let tracked = self
            .shared
            .vibe_processes
            .live(session)
            .into_iter()
            .find(|item| item.id == id)
            .ok_or_else(ownership_unconfirmed)?;
        if expected.is_some_and(|process| process != tracked.process) {
            return Err(ownership_unconfirmed());
        }
        if !self
            .shared
            .procmon
            .registry()
            .for_session(session)
            .iter()
            .any(|item| item.process == tracked.process)
        {
            return Err(ownership_unconfirmed());
        }
        #[cfg(test)]
        self.shared.vibe_processes.pause_stop_for_test().await;
        let outcome = self
            .stop_registered_process(session, tracked.process)
            .await
            .map_err(|error| {
                if error.code == ErrorCode::Denied {
                    ownership_unconfirmed()
                } else {
                    error
                }
            })?;
        if outcome.already_gone {
            return Err(not_here());
        }
        if !outcome.gone {
            return Err(CoreError::new(
                ErrorCode::Internal,
                "Background process is still running",
            ));
        }
        Ok(())
    }

    /// Confirm only after the caller has stopped the original native process.
    pub(crate) async fn confirm_background_stop(
        &self,
        params: &Value,
        send: impl Future<Output = Result<Reply, GateError>>,
    ) -> Result<Reply, CoreError> {
        tokio::time::timeout(Duration::from_secs(2), async {
            match send.await {
                Ok(reply) if stop_record_confirmed(&reply.result, params) => return Ok(reply),
                Err(error) if stop_record_pending(&error, params) => {
                    tracing::debug!(%error, "Checking the Vibe process record after local Stop");
                }
                other => return Err(not_confirmed(&unconfirmed_cause(&other, params), params)),
            }
            // The live manager can drop the process before the terminal status is committed.
            // Give Vibe time to settle, then read the exact owner once without resuming or sending Stop again.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut reply = self
                .shared
                .gate
                .call(
                    "session/read",
                    json!({"sessionId": params["sessionId"], "history": null, "turns": null}),
                    None,
                )
                .await
                .map_err(|error| {
                    not_confirmed(&format!("the record read failed: {error}"), params)
                })?;
            reply.result =
                terminal_stop_record(&reply.result["state"], params).ok_or_else(|| {
                    not_confirmed(
                        "the original owner's record has no terminal row for the process",
                        params,
                    )
                })?;
            Ok(reply)
        })
        .await
        .unwrap_or_else(|_| {
            Err(not_confirmed(
                "Vibe did not answer within 2 seconds",
                params,
            ))
        })
    }

    async fn finish_background_stop(&self, params: &Value) -> Result<(), CoreError> {
        self.confirm_background_stop(
            params,
            self.shared.gate.call(BACKGROUND_STOP, params.clone(), None),
        )
        .await
        .map(|_| ())
    }

    #[cfg(all(test, unix))]
    pub(crate) fn vibe_processes_for_test(&self, session_id: &str) -> Vec<SessionProcessView> {
        self.vibe_processes(session_id)
    }

    /// Vibe's background processes of the session, from the store's copy of its state.
    fn vibe_processes(&self, session_id: &str) -> Vec<SessionProcessView> {
        let state = self.shared.store.view(session_id).map(|v| v.state);
        let mut items: Vec<SessionProcessView> = state
            .as_ref()
            .and_then(|s| s.pointer("/backgroundProcesses"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let id = p.get("processId").and_then(Value::as_str)?;
                Some(SessionProcessView {
                    id: format!("vibe:{id}"),
                    kind: "vibe".to_owned(),
                    command: p.get("command").and_then(Value::as_str).map(str::to_owned),
                    status: match p.get("status").and_then(Value::as_str) {
                        Some("running") => "unconfirmed",
                        Some(status) => status,
                        None => "unknown",
                    }
                    .to_owned(),
                    pid: None,
                    ports: Vec::new(),
                    earlier: false,
                })
            })
            .collect();
        let owners = self.shared.vibe_processes.predecessors(session_id);
        let mut visible = vec![session_id.to_owned()];
        visible.extend(owners.iter().cloned());
        let live = self.shared.vibe_processes.live_for(&visible);
        for tracked in live.iter().filter(|t| t.session == session_id).cloned() {
            let id = format!("vibe:{}", tracked.id);
            if let Some(item) = items.iter_mut().find(|item| item.id == id) {
                item.pid = Some(tracked.process.pid);
                item.status = "running".into();
            } else {
                items.push(SessionProcessView {
                    id,
                    kind: "vibe".into(),
                    command: Some(tracked.command),
                    status: "running".into(),
                    pid: Some(tracked.process.pid),
                    ports: Vec::new(),
                    earlier: false,
                });
            }
        }
        for tracked in live.into_iter().filter(|t| t.session != session_id) {
            items.push(SessionProcessView {
                id: earlier_id(&tracked.session, &tracked.id),
                kind: "vibeEarlier".into(),
                command: Some(tracked.command),
                status: "running".into(),
                pid: Some(tracked.process.pid),
                ports: Vec::new(),
                earlier: false,
            });
        }
        items
    }

    /// Look up a predecessor receipt only while its lineage and original monitor ownership still agree.
    fn earlier_process(
        &self,
        session_id: &str,
        id: &str,
    ) -> Option<crate::vibe_processes::Tracked> {
        let (owner, process_id) = parse_earlier(id)?;
        if !self
            .shared
            .vibe_processes
            .predecessors(session_id)
            .contains(&owner)
        {
            return None;
        }
        let tracked = self
            .shared
            .vibe_processes
            .live(&owner)
            .into_iter()
            .find(|item| item.id == process_id)?;
        self.shared
            .procmon
            .registry()
            .for_session(&owner)
            .iter()
            .any(|entry| entry.process == tracked.process)
            .then_some(tracked)
    }

    /// The agent's live `process_start` processes of the session.
    async fn started_processes(
        &self,
        session_id: &str,
    ) -> Result<Vec<SessionProcessView>, CoreError> {
        let Some(tools) = self.shared.agent_tools.clone() else {
            return Ok(Vec::new());
        };
        let shared = self.shared.clone();
        let id = session_id.to_owned();
        let found =
            blocking(move || crate::agent_tools::panel::started(&shared, &tools, &id)).await?;
        Ok(found
            .into_iter()
            .map(|s| SessionProcessView {
                id: started_id(s.process),
                kind: "started".to_owned(),
                command: s.command,
                status: "running".to_owned(),
                pid: Some(s.process.pid),
                ports: s.ports,
                earlier: s.earlier,
            })
            .collect())
    }

    /// The listening processes started in the session's Terminal tab: each listening process in a terminal shell's
    /// tree (the shell itself excluded), named by its executable.
    async fn terminal_processes(
        &self,
        session_id: &str,
    ) -> Result<Vec<SessionProcessView>, CoreError> {
        let monitor = self.shared.procmon.clone();
        let id = session_id.to_owned();
        blocking(move || {
            let Ok(snapshot) = monitor.scan() else {
                return Vec::new();
            };
            let shells: Vec<ProcessRef> = monitor
                .registry()
                .for_session(&id)
                .into_iter()
                .filter(|p| p.label == crate::terminal_procmon::LABEL)
                .map(|p| p.process)
                .filter(|shell| {
                    snapshot
                        .alive(shell.pid)
                        .is_some_and(|p| p.start == Some(shell.start))
                })
                .collect();
            let mut found: Vec<SessionProcessView> = Vec::new();
            for listener in &snapshot.listeners {
                let Some(info) = listener.pid.and_then(|pid| snapshot.alive(pid)) else {
                    continue;
                };
                let Some(process) = info.reference() else {
                    continue;
                };
                if !shells
                    .iter()
                    .any(|shell| shell.pid != info.pid && snapshot.descends_from(info.pid, *shell))
                {
                    continue;
                }
                let item_id = terminal_id(process);
                if let Some(item) = found.iter_mut().find(|i| i.id == item_id) {
                    if !item.ports.contains(&listener.port) {
                        item.ports.push(listener.port);
                        item.ports.sort_unstable();
                    }
                    continue;
                }
                found.push(SessionProcessView {
                    id: item_id,
                    kind: "terminal".to_owned(),
                    command: info.exe_name(),
                    status: "running".to_owned(),
                    pid: Some(info.pid),
                    ports: vec![listener.port],
                    earlier: false,
                });
            }
            found
        })
        .await
    }

    /// `processes session`.
    pub(crate) async fn session_panel(
        &self,
        session_id: &str,
    ) -> Result<ProcessesResult, CoreError> {
        let mut items = self.started_processes(session_id).await?;
        let started: Vec<Option<u32>> = items.iter().map(|i| i.pid).collect();
        // A process the agent started is listed once, as the agent's, also when a terminal is its ancestor.
        items.extend(
            self.terminal_processes(session_id)
                .await?
                .into_iter()
                .filter(|t| !started.contains(&t.pid)),
        );
        items.extend(self.vibe_processes(session_id));
        // Running first, then the rest in the order found.
        items.sort_by_key(|i| i.status != "running");
        Ok(ProcessesResult::Session { items })
    }

    /// `processes output`.
    pub(crate) async fn panel_output(
        &self,
        session_id: &str,
        id: &str,
    ) -> Result<ProcessesResult, CoreError> {
        if id.starts_with("vibe-earlier:") {
            self.earlier_process(session_id, id).ok_or_else(not_here)?;
            return Ok(ProcessesResult::Output {
                id: id.to_owned(),
                available: false,
                text: String::new(),
            });
        }
        if let Some(process_id) = id.strip_prefix("vibe:") {
            if !self.vibe_processes(session_id).iter().any(|p| p.id == id) {
                return Err(not_here());
            }
            let text = self.vibe_panel_tail(session_id, process_id).await?;
            return Ok(ProcessesResult::Output {
                id: id.to_owned(),
                available: text.is_some(),
                text: text.unwrap_or_default(),
            });
        }
        if id.starts_with("terminal:") {
            if !self
                .terminal_processes(session_id)
                .await?
                .iter()
                .any(|p| p.id == id)
            {
                return Err(not_here());
            }
            // Its output is in the Terminal tab.
            return Ok(ProcessesResult::Output {
                id: id.to_owned(),
                available: false,
                text: String::new(),
            });
        }
        let process = parse_started(id).ok_or_else(not_here)?;
        if !self
            .started_processes(session_id)
            .await?
            .iter()
            .any(|p| p.id == id)
        {
            return Err(not_here());
        }
        let Some(tools) = self.shared.agent_tools.clone() else {
            return Err(not_here());
        };
        let text = blocking(move || crate::agent_tools::panel::tail(&tools, process)).await?;
        Ok(ProcessesResult::Output {
            id: id.to_owned(),
            available: text.is_some(),
            text: text.unwrap_or_default(),
        })
    }

    /// Read live output when possible, using the monitor's last tail during a transport outage.
    async fn vibe_panel_tail(
        &self,
        session_id: &str,
        process_id: &str,
    ) -> Result<Option<String>, CoreError> {
        const METHOD: &str = "session/backgroundProcess/output";
        let params = json!({"sessionId": session_id, "processId": process_id, "fromEnd": true,
            "cursor": 0, "waitMs": 0, "maxBytes": VIBE_TAIL});
        let retained = || {
            // A live predecessor receipt can outlast the chat. Cached bytes need an exact row
            // in the currently loaded owner as well as a matching monitor key.
            let view = self.shared.store.view(session_id)?;
            view.state["backgroundProcesses"]
                .as_array()?
                .iter()
                .find(|row| row["processId"].as_str() == Some(process_id))?;
            self.shared
                .procmon
                .background_output_tail(session_id, process_id)
                .map(|text| vw_terminal::strip_ansi(&text))
        };
        if !self.shared.channels.has_channel(session_id)
            && let Some(text) = retained()
        {
            self.shared
                .gate
                .check(METHOD, &params, None)
                .map_err(|error| CoreError::from_gate(METHOD, &error))?;
            return Ok(Some(text));
        }
        match self.shared.gate.call(METHOD, params, None).await {
            Ok(reply) => {
                let text = reply.result["outputBase64"]
                    .as_str()
                    .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
                    // Native PTYs, including Windows ConPTY, send terminal controls in this stream.
                    .map(|bytes| vw_terminal::strip_ansi(&String::from_utf8_lossy(&bytes)));
                Ok(text)
            }
            Err(error) => {
                if matches!(
                    error,
                    GateError::Transport(
                        vw_rpc::RpcError::ServerDead(_) | vw_rpc::RpcError::Timeout { .. }
                    )
                ) && let Some(text) = retained()
                {
                    return Ok(Some(text));
                }
                Err(CoreError::from_gate(METHOD, &error))
            }
        }
    }

    /// Stop a predecessor only as a person, after a second native confirmation naming the process.
    pub(crate) async fn panel_stop_as(
        &self,
        origin: crate::Origin,
        session_id: &str,
        id: &str,
    ) -> Result<ProcessesResult, CoreError> {
        if !id.starts_with("vibe-earlier:") {
            return self.panel_stop(session_id, id).await;
        }
        if crate::command_origin::debug_api_acts(&self.shared, origin) {
            return Err(CoreError::new(
                ErrorCode::Denied,
                "That process belongs to an earlier chat. Only a person can stop it from this chat's Processes panel.",
            ));
        }
        let tracked = self.earlier_process(session_id, id).ok_or_else(not_here)?;
        let request = vw_gate::ConfirmationRequest {
            method: "processes/stopSession".into(),
            requester: crate::command_origin::requester(origin),
            summary: format!(
                "Stop {} (pid {}) from the earlier chat {}?",
                vw_gate::dialog_quote(&tracked.command),
                tracked.process.pid,
                vw_gate::dialog_quote(&tracked.session)
            ),
            params: json!({"sessionId": tracked.session, "command": tracked.command, "pid": tracked.process.pid}),
            always: None,
        };
        if self.shared.confirmer.confirm(&request).await != vw_gate::Confirmation::Approved {
            return Err(CoreError::new(
                ErrorCode::Denied,
                "The process was not stopped.",
            ));
        }
        let current = self.earlier_process(session_id, id).ok_or_else(not_here)?;
        if current.process != tracked.process {
            return Err(not_here());
        }
        let params = json!({"sessionId": tracked.session, "processId": tracked.id});
        self.stop_background_locally_expected(&params, None, Some(tracked.process))
            .await?;
        // A chat that is not open (cleared, closed or deleted) is never reopened just to update its Vibe record: Vibe
        // holds no live record of it to confirm. What Vibe Work itself proved, that this exact process ended, is the
        // confirmation, in the shape an open chat's confirmed Stop has.
        if self.shared.channels.has_channel(&tracked.session) {
            self.finish_background_stop(&params).await?;
        } else {
            let record = detached_stop_record(&params).ok_or_else(stop_record_unconfirmed)?;
            tracing::info!(
                session = %tracked.session,
                process = %tracked.id,
                status = %record["status"],
                "Stopped a process of a chat that is not open; its Vibe record was not opened or changed"
            );
        }
        Ok(ProcessesResult::StoppedSession { id: id.to_owned() })
    }

    /// `processes stopSession`.
    pub(crate) async fn panel_stop(
        &self,
        session_id: &str,
        id: &str,
    ) -> Result<ProcessesResult, CoreError> {
        if let Some(process_id) = id.strip_prefix("vibe:") {
            if !self.vibe_processes(session_id).iter().any(|p| p.id == id) {
                return Err(not_here());
            }
            let params = json!({"sessionId": session_id, "processId": process_id});
            self.stop_background_locally(&params, None).await?;
            // Vibe may not answer even after the native process ended; never report that as a confirmed update.
            self.finish_background_stop(&params).await?;
            return Ok(ProcessesResult::StoppedSession { id: id.to_owned() });
        }
        let process = if let Some(rest) = id.strip_prefix("terminal:") {
            let process = parse_ref(rest).ok_or_else(not_here)?;
            if !self
                .terminal_processes(session_id)
                .await?
                .iter()
                .any(|p| p.id == id)
            {
                return Err(not_here());
            }
            process
        } else {
            let process = parse_started(id).ok_or_else(not_here)?;
            if !self
                .started_processes(session_id)
                .await?
                .iter()
                .any(|p| p.id == id)
            {
                return Err(not_here());
            }
            process
        };
        let outcome = self.stop_process_for_user(process).await?;
        if !outcome.gone {
            return Err(still_running(&outcome.remaining));
        }
        Ok(ProcessesResult::StoppedSession { id: id.to_owned() })
    }
}

/// The error for a process that is still running after Stop: one plain sentence for the person, with the process
/// ids that remain kept in the log.
fn still_running(remaining: &[u32]) -> CoreError {
    tracing::warn!(?remaining, "a process was still running after Stop");
    CoreError::new(
        ErrorCode::Internal,
        "The process is still running after Stop. Try Stop again.",
    )
}

#[cfg(test)]
#[path = "session_processes_stop_tests.rs"]
mod stop_tests;

#[cfg(test)]
#[path = "session_processes_tests.rs"]
mod tests;
