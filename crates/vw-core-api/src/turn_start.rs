//! Bridges the gap between Vibe publishing an idle turn and releasing its active task.
//! Uses the gate and session store; any call is retried only on a conflict naming that exact finished turn.
//! Authorized failed deletes are completed by `session_delete`, without resending a destructive request.
//! Also the one place every forwarded call passes: it records a chat's work as started before sending it, and
//! a checked app continuation's Stop test runs here, right before each attempt is sent (`stops.rs`), followed by
//! the last test of the saved instructions (`instructions_refresh::refuse_at_send`).

use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;
use vw_gate::{ConfirmationToken, GateError, Reply};
use vw_rpc::RpcError;

use crate::core::Shared;

pub(crate) async fn call(
    shared: &Shared,
    method: &str,
    params: &Value,
    token: Option<&ConfirmationToken>,
    stop: Option<u64>,
) -> Result<Reply, GateError> {
    if method == "session/delete" {
        return shared.gate.call(method, params.clone(), token).await;
    }
    // Work is marked started before it is sent (any doubt = started); only a refusal from before the send undoes it
    // (`plugin_refresh::unstarted`). Dropping this future keeps the mark.
    let admission = shared.plugin_refresh.admission(method, params);
    // The composer marks a message whose send was already pending when Stop was pressed. This
    // local marker must not be forwarded to Vibe's protocol.
    let mut wire_params = params.clone();
    if let Some(object) = wire_params.as_object_mut() {
        object.remove("vwBrowserStopIntentStale");
    }
    let deadline = Instant::now() + RELEASE_WAIT;
    let mut retry = false;
    loop {
        // No await between this test and the send it guards: a Stop after it waits for the chat's send lock.
        if let Err(stopped) = crate::stops::sendable(shared, stop, method, params) {
            // Only a first attempt never left the core; a retry follows one Vibe answered.
            if !retry {
                admission.refused_by(&stopped);
            }
            return Err(stopped);
        }
        // Same moment, same rule for the saved instructions: a save since the check before work sends nothing.
        if let Some(refused) = crate::instructions_refresh::refuse_at_send(shared, method, params) {
            // Only a first attempt never left the core and must not count as started (a never-used chat that was
            // closed as started would be lost); a retry follows an answer from Vibe that ran nothing.
            if !retry {
                admission.not_sent();
            }
            return Err(refused);
        }
        let at_send = params["sessionId"]
            .as_str()
            .map_or(0, |id| crate::stops::generation(shared, id));
        let result = if let Some(check) =
            crate::instructions_refresh::commit_check(shared, method, params)
        {
            shared
                .gate
                .call_checked(method, wire_params.clone(), token, check)
                .await
        } else {
            shared.gate.call(method, wire_params.clone(), token).await
        };
        if let Ok(reply) = &result {
            if matches!(method, "loops/create" | "session/context/inject")
                && let Some(id) = params["sessionId"].as_str()
            {
                shared
                    .plugin_refresh
                    .promoted(&shared.channels.canonical(id));
            }
            crate::stops::sent_from(
                shared,
                stop,
                at_send,
                method,
                params,
                &reply.result,
                reply.generation,
            );
        }
        let closing = token.is_none()
            && result.as_ref().err().is_some_and(|error| {
                params["sessionId"]
                    .as_str()
                    .and_then(|id| shared.store.view(id))
                    .is_some_and(|view| finished_conflict(&view.state, error))
            });
        if !closing || Instant::now() >= deadline {
            if let Err(error) = &result {
                if !retry && crate::instructions_refresh::is_refusal_at_send(error) {
                    admission.not_sent();
                    return result;
                }
                if !retry {
                    admission.refused_by(error);
                }
            }
            return result;
        }
        retry = true;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// How long a call refused for a turn that already finished waits for that turn's release, which takes longer on a
/// busy computer. Only that exact refusal waits, so a call that ran is never sent twice.
const RELEASE_WAIT: Duration = Duration::from_secs(5);

/// Vibe refused the call (any method: a refusal ran nothing) because the idle session's last turn, already
/// finished, still holds its task.
fn finished_conflict(state: &Value, error: &GateError) -> bool {
    let GateError::Transport(RpcError::Remote { error, .. }) = error else {
        return false;
    };
    let Some(data) = error.data.as_option() else {
        return false;
    };
    if error.code.as_str() != "conflict" || state["session"]["status"]["type"] != "idle" {
        return false;
    }
    // The harness names the turn in `details` (turn/start); the session backend as `activeTurnId` (history clear,
    // rewind and other calls that need an idle session).
    let active = if data["harnessCode"] == "turn_conflict" {
        data["details"]["active_turn_id"].as_str()
    } else {
        data["activeTurnId"].as_str()
    };
    let Some(active) = active else {
        return false;
    };
    state["turns"]
        .as_array()
        .and_then(|turns| turns.last())
        .is_some_and(|turn| {
            turn["id"] == active
                && matches!(
                    turn["status"].as_str(),
                    Some("completed" | "failed" | "interrupted" | "cancelled")
                )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_idle_sessions_exact_finished_task_can_be_retried() {
        let error = |code: &str, turn: &str| {
            GateError::Transport(RpcError::Remote {
                method: "turn/start".into(),
                error: serde_json::from_value(json!({"code":code,"message":"conflict","data":{
                    "harnessCode":"turn_conflict","details":{"active_turn_id":turn}
                }}))
                .unwrap(),
            })
        };
        let mut state = json!({"session":{"status":{"type":"idle"}},"turns":[{"id":"finished","status":"completed"}]});
        assert!(finished_conflict(&state, &error("conflict", "finished")));
        assert!(!finished_conflict(&state, &error("conflict", "another")));
        assert!(!finished_conflict(
            &state,
            &error("internal_error", "finished")
        ));
        state["session"]["status"]["type"] = json!("running");
        assert!(!finished_conflict(&state, &error("conflict", "finished")));
        state["session"]["status"]["type"] = json!("idle");
        state["turns"][0]["status"] = json!("in_progress");
        assert!(!finished_conflict(&state, &error("conflict", "finished")));
    }

    /// Calls such as `session/history/clear` are refused by the session backend, with the turn as `activeTurnId`
    /// and no harness code (a clear right after a turn ended, on a busy computer).
    #[test]
    fn a_session_backend_refusal_for_the_finished_turn_can_be_retried() {
        let error = |code: &str, data: Value| {
            GateError::Transport(RpcError::Remote {
                method: "session/history/clear".into(),
                error: serde_json::from_value(
                    json!({"code":code,"message":"A turn is already running: finished","data":data}),
                )
                .unwrap(),
            })
        };
        let mut state = json!({"session":{"status":{"type":"idle"}},"turns":[{"id":"finished","status":"completed"}]});
        assert!(finished_conflict(
            &state,
            &error("conflict", json!({"activeTurnId":"finished"}))
        ));
        assert!(!finished_conflict(
            &state,
            &error("conflict", json!({"activeTurnId":"another"}))
        ));
        assert!(!finished_conflict(
            &state,
            &error("internal_error", json!({"activeTurnId":"finished"}))
        ));
        assert!(!finished_conflict(&state, &error("conflict", json!({}))));
        state["turns"][0]["status"] = json!("in_progress");
        assert!(!finished_conflict(
            &state,
            &error("conflict", json!({"activeTurnId":"finished"}))
        ));
    }
}
