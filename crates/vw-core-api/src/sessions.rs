//! Store bookkeeping around forwarded calls: results that carry a session state are loaded into
//! the store with the right merge rule, new sessions are tracked for restarts, deleted ones
//! dropped. Applies to typed commands and to the generic `call` alike, so the store can never
//! miss a session that a client created.
//!
//! Depends on: vw-session (`LoadKind`, store), vw-supervisor (tracking), `session_end` (delete), `handoff`
//! (a result that moved the conversation to a new id), `core::Shared`, `error`, `view`. Called by:
//! `dispatch` after every successful gate call.
//! Invariants:
//! - Which methods load what (vw-session `LoadKind` docs): `session/start` and `session/fork`
//!   load a new session; `session/resume` and `session/continue` a resumed one; `session/rewind`,
//!   `session/compact` and `session/history/clear` replace the state (a rewind that is not in
//!   place yields a new session id, which is loaded as new); `session/read` merges a page.
//! - The store update is handed to the pump (bounded channel) for callbacks and resyncs.

use std::sync::Arc;

use serde_json::Value;
use vw_session::LoadKind;

use crate::changes::CleanupIssue;
use crate::core::Shared;
use crate::error::CoreError;
use crate::view::SessionSnapshot;

/// Final client-only projections, after the store has observed the real result. Git credentials
/// never leave the core; a send-time recovery keeps the old Interrupted row while Stop settles.
pub(crate) fn project_client(shared: &Shared, method: &str, params: &Value, result: &mut Value) {
    *result = crate::secret_scrub::git_listing(method, std::mem::take(result));
    if matches!(effect(method), Effect::Load(_))
        && let Some(state) = result.get_mut("state")
    {
        shared.store.project_archive(state);
    }
    if let Some(id) = params["sessionId"].as_str()
        && let Some(state) = result.get_mut("state")
    {
        shared.interrupted_send.project(id, state);
    }
    if let Some(state) = result.get_mut("state") {
        let session = state
            .pointer("/session/id")
            .and_then(Value::as_str)
            .filter(|id| method != "session/read" || params["sessionId"].as_str() == Some(*id))
            .map(str::to_owned);
        crate::browser_receipt_projection::snapshot(shared, session.as_deref(), state);
        if matches!(effect(method), Effect::Load(_))
            && let Some(id) = session
        {
            shared.store.project_subagent_stop(&id, state);
        }
    }
    if method == "session/history/list"
        && let Some(items) = result.get_mut("items")
    {
        crate::browser_receipt_projection::items(shared, params["sessionId"].as_str(), items);
    }
}

/// How a method's result touches the store.
enum Effect {
    Load(LoadKind),
    Delete,
    Archive,
    None,
}

fn effect(method: &str) -> Effect {
    match method {
        "session/start" | "session/fork" => Effect::Load(LoadKind::New),
        "session/resume" | "session/continue" => Effect::Load(LoadKind::Resume),
        "session/rewind" | "session/compact" | "session/history/clear" => {
            Effect::Load(LoadKind::Replace)
        }
        "session/read" => Effect::Load(LoadKind::Read),
        "session/delete" => Effect::Delete,
        "session/archive" => Effect::Archive,
        _ => Effect::None,
    }
}

/// Methods that may hand the source chat's resources to a replacement chat.
pub(crate) fn can_hand_off(method: &str) -> bool {
    matches!(
        method,
        "session/rewind" | "session/compact" | "session/history/clear"
    )
}

/// Applies the store effect of a successful `method` call. Returns the Changes cleanup issue, if any.
///
/// # Errors
/// [`CoreError`] (`internal`) when a loading method's result carries no usable state.
#[cfg(test)]
pub(crate) async fn observe(
    shared: &Arc<Shared>,
    method: &str,
    params: &Value,
    result: &Value,
) -> Result<Option<CleanupIssue>, CoreError> {
    observe_from(shared, method, params, result, None).await
}

pub(crate) async fn observe_from(
    shared: &Arc<Shared>,
    method: &str,
    params: &Value,
    result: &Value,
    generation: Option<u64>,
) -> Result<Option<CleanupIssue>, CoreError> {
    observe_fenced_from(shared, method, params, result, generation, None).await
}

fn apply_load(
    shared: &Arc<Shared>,
    method: &str,
    generation: Option<u64>,
    state: Value,
    kind: LoadKind,
    fence: Option<&vw_session::ResumeFence>,
) -> Result<vw_session::Applied, CoreError> {
    match generation {
        Some(generation) => {
            let result = if kind == LoadKind::Resume {
                shared.store.load_resume_from(generation, state, fence)
            } else {
                shared.store.load_from(generation, state, kind)
            };
            result
                .map_err(|e| CoreError::bad_result(method, &e.to_string()))?
                .ok_or_else(|| superseded(method))
        }
        None => shared
            .store
            .load(state, kind)
            .map_err(|e| CoreError::bad_result(method, &e.to_string())),
    }
}

pub(crate) async fn observe_fenced_from(
    shared: &Arc<Shared>,
    method: &str,
    params: &Value,
    result: &Value,
    generation: Option<u64>,
    fence: Option<&vw_session::ResumeFence>,
) -> Result<Option<CleanupIssue>, CoreError> {
    if let Some(generation) = generation {
        let Some(boundary) = shared.store.advance_generation(generation) else {
            return Err(superseded(method));
        };
        shared.channels.deliver_boundary(boundary);
    }
    observe_before_effect(shared, method, params, result, generation).await;
    match effect(method) {
        Effect::None => Ok(None),
        Effect::Archive => {
            if let Some(id) = params["sessionId"].as_str().filter(|id| !id.is_empty()) {
                match (params["archived"].as_bool(), result.get("archivedAt")) {
                    (Some(true), Some(at)) if at.as_i64().is_some() => {
                        shared.store.confirm_archive(id, at.as_i64(), generation);
                    }
                    (Some(false), Some(Value::Null)) => {
                        shared.store.confirm_archive(id, None, generation);
                    }
                    _ => {}
                }
            }
            crate::session_end::archive_decision(shared, params).await;
            crate::worktrees_restore::unarchived(shared, params).await?;
            Ok(None)
        }
        Effect::Delete => {
            if let Some(id) = params.get("sessionId").and_then(Value::as_str) {
                // Everything of a deleted session ends in one place (`session_end.rs`).
                return Ok(crate::session_end::deleted(shared, id)
                    .await
                    .then_some(CleanupIssue::FilesRetained));
            }
            Ok(None)
        }
        Effect::Load(kind) => {
            let state = result
                .get("state")
                .filter(|s| s.is_object())
                .cloned()
                .ok_or_else(|| CoreError::bad_result(method, "state"))?;
            let id = state
                .pointer("/session/id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| CoreError::bad_result(method, "state.session.id"))?;
            if kind == LoadKind::Resume {
                crate::worktrees_restore::resumed(shared, &state).await?;
            }
            // A resume/import, rewind or compaction that produced another session is new for the
            // store (local-only until listed), not a replacement of the source.
            let source = params.get("sessionId").and_then(Value::as_str);
            let kind = match kind {
                LoadKind::Resume | LoadKind::Replace if source.is_some_and(|s| s != id) => {
                    LoadKind::New
                }
                other => other,
            };
            if kind != LoadKind::Read {
                let previous = shared.store.view(&id);
                if let Err(reason) = crate::session_folders::check(
                    &shared.instructions.own_home,
                    &state,
                    previous.as_ref().map(|view| &view.state),
                ) {
                    shared.channels.close(&id).await;
                    return Err(CoreError::bad_result(method, &reason));
                }
            }
            // file the session (a new one by hint, source, folder; a resumed one only if never seen).
            crate::projects_filing::loaded(shared, params, &state, kind == LoadKind::New).await;
            let applied = apply_load(shared, method, generation, state, kind, fence)?;
            // A replacement must reach the pump even if this future is cancelled before its
            // bounded load notification. Its combined effects are delivered exactly once.
            let applied = if applied.boundary_generation.is_some() {
                shared.channels.deliver_boundary(applied);
                None
            } else {
                Some(applied)
            };
            shared.history_loading.start(shared, &id);
            if kind != LoadKind::Read {
                shared.supervisor.track_session(&id);
                shared.access.observe_request(method, &id, params);
                crate::stops::conditions_changed(shared);
                if crate::working_note::mcp_disabled(&shared.instructions.own_home) {
                    shared.emit(crate::CoreEvent::Alert {
                        session_id: Some(id.clone()),
                        kind: crate::AlertKind::ToolsUnavailable,
                        message: crate::working_note::MCP_DISABLED.to_owned(),
                    });
                }
            }
            // Bounded channel: waits if the pump is behind; fails only when the pump is gone,
            // which happens only during shutdown.
            if let Some(applied) = applied {
                let _ = shared.loads.send(applied).await;
            }
            let cleanup_issue = observe_handoff(shared, method, source, &id).await;
            crate::projects::retry_linked_folders(shared).await;
            Ok(cleanup_issue)
        }
    }
}

// On a replacement, resources follow the new ID. A fork keeps its source's.
async fn observe_handoff(
    shared: &Arc<Shared>,
    method: &str,
    source: Option<&str>,
    destination: &str,
) -> Option<CleanupIssue> {
    if can_hand_off(method)
        && let Some(source) = source.filter(|source| *source != destination)
    {
        return crate::handoff::handed_off(shared, source, destination).await;
    }
    None
}

async fn observe_before_effect(
    shared: &Arc<Shared>,
    method: &str,
    params: &Value,
    result: &Value,
    generation: Option<u64>,
) {
    // Observe the accepted profile and only a runtime from an attached, verified channel.
    if let Some(id) = params.get("sessionId").and_then(Value::as_str) {
        let previous_mode = crate::chrome_control::chat_mode(shared, id);
        if matches!(
            method,
            "session/approvalPolicy/update" | "session/agent/update"
        ) {
            shared.access.observe_request(method, id, params);
        }
        if let Some(runtime) = result
            .get("runtime")
            .filter(|_| shared.channels.has_channel(id))
        {
            shared.access.observe_runtime(id, runtime);
        }
        crate::chrome_control::mode_changed(shared, id, previous_mode.as_deref());
    }
    if matches!(method, "turn/start" | "turn/retry") {
        // An accepted turn is visible before its later channel events.
        if let (Some(id), Some(turn)) = (params["sessionId"].as_str(), result.get("turn")) {
            if let Some(generation) = generation {
                let applied = shared.store.note_accepted_turn_from(generation, id, turn);
                shared.channels.deliver_boundary(applied);
            } else {
                let _ = shared.store.note_accepted_turn(id, turn);
            }
        }
        Box::pin(crate::model_choices::turn_started(shared, params)).await;
    }
}

fn superseded(method: &str) -> CoreError {
    CoreError::new(
        crate::ErrorCode::ServerUnavailable,
        "Vibe could not finish this request. Try again when Vibe reconnects.",
    )
    .with_method(method)
}

/// The store's snapshot of a loaded session.
///
/// # Errors
/// [`CoreError`] `notFound` when the session is not loaded.
pub(crate) fn snapshot(shared: &Shared, id: &str) -> Result<SessionSnapshot, CoreError> {
    shared
        .store
        .view(id)
        .map(|view| {
            let mut snapshot = SessionSnapshot::from(view);
            super::agent_tools::shell_commands::project(shared, &mut snapshot.state);
            #[cfg(feature = "video")]
            crate::video_projection::apply(shared, &mut snapshot.state);
            crate::edit_preview::project(shared, &mut snapshot.state);
            crate::chrome_control::project_approvals(shared, &mut snapshot.state);
            crate::paused_tools_gate::mark_held_calls(shared, &mut snapshot.state);
            shared.protected_changes.overlay(id, &mut snapshot.state);
            crate::ask::tool_calls::overlay(shared, id, &mut snapshot.state);
            snapshot.access_mode =
                crate::restore::display_mode(shared, id, &snapshot.state["session"]);
            shared.interrupted_send.project(id, &mut snapshot.state);
            crate::browser_receipt_projection::snapshot(shared, Some(id), &mut snapshot.state);
            snapshot
        })
        .ok_or_else(|| CoreError::not_loaded(id))
}

/// The server result without its (large) `state`, for `CommandResult::Session::detail`.
pub(crate) fn detail(result: &Value) -> Value {
    let mut detail = result.clone();
    if let Some(object) = detail.as_object_mut() {
        object.remove("state");
    }
    detail
}

/// Native unified snapshots omit accepted extra roots and transient client observations. Normalize before
/// bookkeeping and before returning the reply, so the window and Debug API read the stream's meaning.
pub(crate) fn project_result(shared: &Shared, method: &str, params: &Value, result: &mut Value) {
    crate::provider_errors::value(result);
    crate::ask::tool_calls::project_never(result);
    super::agent_tools::shell_commands::project(shared, result);
    #[cfg(feature = "video")]
    crate::video_projection::apply(shared, result);
    crate::edit_preview::project(shared, result);
    crate::chrome_control::project_approvals(shared, result);
    crate::paused_tools_gate::mark_held_calls(shared, result);
    let Some(state) = result.get_mut("state").filter(|s| s.is_object()) else {
        return;
    };
    if method == "session/read" {
        *state = shared.store.project_read(std::mem::take(state));
    } else if matches!(effect(method), Effect::Load(_)) {
        let source = params["sessionId"]
            .as_str()
            .or_else(|| params["sourceSessionId"].as_str());
        let roots = params
            .pointer("/agentConfig/workspaceRoots")
            .cloned()
            .or_else(|| {
                source
                    .filter(|_| method != "session/resume")
                    .and_then(|id| shared.store.view(id))
                    .map(|v| v.state["session"]["workspaceRoots"].clone())
            });
        if state["session"]["workspaceRoots"]
            .as_array()
            .is_some_and(Vec::is_empty)
            && let Some(roots) = roots.filter(Value::is_array)
        {
            state["session"]["workspaceRoots"] = roots;
        }
    }
    // Continue has no requested ID: the returned ID selects the loaded session, if any.
    if matches!(effect(method), Effect::Load(LoadKind::Resume))
        && params["sessionId"]
            .as_str()
            .is_none_or(|id| state.pointer("/session/id").and_then(Value::as_str) == Some(id))
    {
        *state = shared.store.project_resume(std::mem::take(state));
    }
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;
