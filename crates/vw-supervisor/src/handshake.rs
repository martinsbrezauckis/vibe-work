//! The `initialize` handshake: our client info and capabilities, then the `initialized`
//! notification.
//!
//! Depends on: vw-rpc, vw-protocol (`InitializeParams`, `InitializeResponse`). Called by:
//! `supervisor` after every spawn.
//! Invariant: a connection is handed to callers only after `initialize` answered and
//! `initialized` was sent (the server answers `not_initialized` otherwise, `protocol.py:2353`).

use std::time::Duration;

use serde_json::json;
use vw_protocol::{
    AgentEntrypoint, CallbackKind, ClientCapabilities, ClientInfo, InitializeParams,
    InitializeResponse, Maybe,
};
use vw_rpc::{Connection, RequestOptions, RpcError};

/// Default client identity: name `vibe-work`, this crate's version, entrypoint `programmatic`, and
/// the callback kinds used by the client (`approval`, `user_input`).
#[must_use]
pub fn default_initialize_params() -> InitializeParams {
    InitializeParams {
        client_info: ClientInfo {
            name: "vibe-work".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: Maybe::Value("Vibe Work".to_owned()),
            // Vibe 3.1.4 reserves `desktop` for a connection-provided OAuth
            // sign-in and refuses its API-key environment fallback. Vibe Work
            // owns an API key and injects it into the private child instead.
            entrypoint: Some(AgentEntrypoint::Programmatic),
            terminal_emulator: None,
        },
        capabilities: Some(ClientCapabilities {
            callback_kinds: Some(vec![CallbackKind::Approval, CallbackKind::UserInput]),
            client_tools: None,
            // Vibe Work does not offer `session/spawn`, so the agent gets no `vibe.start_session` tool.
            session_spawn: None,
            // Cross-chat tools need a separate design for VW's folder and vault boundaries.
            session_peers: None,
            session_peer_restore: Some(false),
            // The app owns chat titles; no agent tool may rename a peer chat.
            session_peer_rename: Some(false),
            session_peer_mark_seen: None,
            session_peer_pin: Some(false),
            // Vibe's `enter_worktree` may move the chat into its own working copy. The launcher leaves the tool's
            // native permission default in place and keeps the separate worktree instruction out of the prompt.
            agent_worktrees: Some(true),
            // Vibe Work has no agent-managed project capability. A chat's
            // project remains owned by the desktop app.
            agent_projects: None,
            child_session_events: None,
            agent_plugins: None,
            client_tool_definitions: None,
            disabled_notifications: None,
            // Vibe Work does not lend its sign-in tokens to Vibe, so Vibe never sends
            // `platformCredentials/resolve` and keeps its own sign-in.
            platform_credentials: Maybe::Absent,
            // The app's close contract ends work; never opt in to background-turn resumption.
            resume_left_turns: Some(false),
            mcp_server_apps: Some(false),
            session_states: Some(false),
            idle_session_release: Some(false),
        }),
        account: Maybe::Absent,
        // There is no persisted app-instance identity or adopted left-turn recovery flow.
        client_instance: Maybe::Absent,
    }
}

/// Runs `initialize` (bounded by `timeout`) and sends `initialized`.
///
/// # Errors
/// Any [`RpcError`] from the request (a dead server, a timeout, an error answer, a result that
/// does not match the generated `InitializeResponse`).
pub async fn handshake(
    conn: &Connection,
    params: &InitializeParams,
    timeout: Duration,
) -> Result<InitializeResponse, RpcError> {
    let encoded = serde_json::to_value(params).map_err(|source| RpcError::Encode {
        method: "initialize".to_owned(),
        source,
    })?;
    let result = conn
        .request_with("initialize", encoded, RequestOptions::timeout(timeout))
        .await?;
    let response: InitializeResponse =
        serde_json::from_value(result).map_err(|source| RpcError::Decode {
            method: "initialize".to_owned(),
            source,
        })?;
    conn.notify("initialized", json!({})).await?;
    Ok(response)
}

#[cfg(test)]
mod tests {
    #[test]
    fn unadopted_background_and_peer_capabilities_are_explicitly_disabled() {
        let raw = serde_json::to_value(super::default_initialize_params()).unwrap();
        assert_eq!(raw["capabilities"]["resumeLeftTurns"], false);
        assert_eq!(raw["capabilities"]["sessionPeerRename"], false);
        for key in [
            "sessionPeerPin",
            "mcpServerApps",
            "sessionStates",
            "idleSessionRelease",
        ] {
            assert_eq!(raw["capabilities"][key], false, "{key}");
        }
        assert!(raw.get("clientInstance").is_none());
    }

    #[test]
    fn host_execution_capabilities_remain_unadvertised() {
        let raw = serde_json::to_value(super::default_initialize_params()).unwrap();
        for key in [
            "clientTools",
            "clientToolDefinitions",
            "agentPlugins",
            "agentProjects",
        ] {
            assert!(raw["capabilities"].get(key).is_none(), "{key}");
        }
        assert!(
            raw.get("account").is_none(),
            "account comes from Vibe's own login"
        );
    }

    #[test]
    fn app_managed_api_key_uses_programmatic_credential_selection() {
        let raw = serde_json::to_value(super::default_initialize_params()).unwrap();
        assert_eq!(raw["clientInfo"]["entrypoint"], "programmatic");
        assert_eq!(raw["clientInfo"]["name"], "vibe-work");
        assert_eq!(raw["clientInfo"]["title"], "Vibe Work");
        assert!(raw["capabilities"].get("platformCredentials").is_none());
        assert!(raw.get("account").is_none());
    }
}
