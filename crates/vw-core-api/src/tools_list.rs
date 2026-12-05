//! `tools/list`, answered by Vibe Work: Vibe's unified harness has no such method (it answers `method_not_found`),
//! so the gate denies it. The answer comes from the session's `runtime/read`, in the old method's shape
//! (`{"tools": [{"name", "isCustom"}]}`): Vibe's own tools as Vibe names them, then the tools of each MCP server in
//! the same reply (plugin servers included) as `<server>.<tool>` with `isCustom: true`; tools Vibe reports as
//! turned off are left out. On Windows the verified Cut attachment also has to be live, since Vibe can
//! retain the last snapshot after the desktop withdraws the connection. The model uses Vibe's tool search.
//!
//! Depends on: `dispatch` (`Core::forward`, so `runtime/read` passes the gate as any read). Called by: `dispatch`
//! (a `Call` of `tools/list`, from the window or the Debug API).

use serde_json::{Value, json};

use crate::command::{CommandResult, Origin};
use crate::core::Core;
use crate::error::CoreError;

/// The method answered here.
pub(crate) const METHOD: &str = "tools/list";

/// Reads `runtime/read` with the caller's params (`sessionId`) and answers the tool list.
pub(crate) async fn answer(
    core: &Core,
    origin: Origin,
    params: Value,
) -> Result<CommandResult, CoreError> {
    #[cfg(all(windows, target_arch = "x86_64"))]
    let session_id = params["sessionId"].as_str().map(str::to_owned);
    let reply = core.forward(origin, "runtime/read", params, None).await?;
    let runtime = &reply.result["runtime"];
    #[cfg(all(windows, target_arch = "x86_64"))]
    let withdraw_verified_cut = cut_attachment_gone(core, session_id.as_deref(), runtime).await;
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    let withdraw_verified_cut = false;
    Ok(CommandResult::Reply {
        result: from_runtime(runtime, withdraw_verified_cut),
        client_user_message_id: None,
        user_entry_ids: Vec::new(),
    })
}

/// Shape of the synthetic Cut row projected by the guarded Vibe adapter.
fn verified_cut_row(source: &Value) -> bool {
    source["name"] == "shellx-cut"
        && source["kind"] == "server"
        && source["transport"] == "stdio"
        && source["pluginName"].is_null()
}

#[cfg(all(windows, target_arch = "x86_64"))]
async fn cut_attachment_gone(core: &Core, session_id: Option<&str>, runtime: &Value) -> bool {
    let (Some(cut), Some(id)) = (&core.shared.cut_connector, session_id) else {
        return false;
    };
    if !runtime
        .pointer("/mcp/sources")
        .and_then(Value::as_array)
        .is_some_and(|sources| sources.iter().any(verified_cut_row))
    {
        return false;
    }
    let id = core.shared.channels.canonical(id);
    // The ordinary Developer connection can use the same name and transport.
    // Only the synthetic row depends on the desktop's verified attachment.
    !cut.attached(&id).await
        && !crate::connectors_config::configured_servers(&core.shared.instructions.own_home)
            .iter()
            .any(|server| crate::cut_connector::cut_name(&server.name))
}

/// The tool list in a `runtime/read` snapshot.
fn from_runtime(runtime: &Value, withdraw_verified_cut: bool) -> Value {
    let mut tools: Vec<Value> = runtime["tools"].as_array().cloned().unwrap_or_default();
    // Vibe 3.0.4 omits this flag on built-ins; the legacy tools/list shape still includes it.
    for tool in tools.iter_mut().filter_map(Value::as_object_mut) {
        tool.entry("isCustom").or_insert(Value::Bool(false));
    }
    for source in runtime
        .pointer("/mcp/sources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if withdraw_verified_cut && verified_cut_row(source) {
            continue;
        }
        let Some(server) = source["name"].as_str() else {
            continue;
        };
        for tool in source["tools"].as_array().into_iter().flatten() {
            if let Some(name) = tool["name"].as_str()
                && tool["enabled"] != false
            {
                tools.push(json!({"name": format!("{server}.{name}"), "isCustom": true}));
            }
        }
    }
    json!({ "tools": tools })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_tools_then_each_servers_enabled_tools() {
        let runtime = json!({
            "tools": [{"name": "bash", "isCustom": false}, {"name": "read_file"}],
            "mcp": {"sources": [
                {"name": "chrome_control", "status": "enabled", "tools": [
                    {"name": "chrome_status", "enabled": true},
                    {"name": "chrome_off", "enabled": false},
                    {"name": "chrome_open"}
                ]},
                {"name": "broken", "status": "failed", "tools": []}
            ]}
        });
        assert_eq!(
            from_runtime(&runtime, false),
            json!({"tools": [
                {"name": "bash", "isCustom": false},
                {"name": "read_file", "isCustom": false},
                {"name": "chrome_control.chrome_status", "isCustom": true},
                {"name": "chrome_control.chrome_open", "isCustom": true}
            ]})
        );
    }

    #[test]
    fn stopped_verified_cut_is_withdrawn_while_other_sources_stay_listed() {
        // The Full access chat can still carry this pre-Off snapshot even though the
        // verified Cut attachment is gone. Other connectors still have live tools.
        let runtime = json!({
            "tools": [{"name": "read_file"}],
            "mcp": {"sources": [
                {"name": "shellx-cut", "kind": "server", "transport": "stdio",
                 "status": "enabled", "tools": [{"name": "project_list", "enabled": true}]},
                {"name": "fixture", "kind": "server", "transport": "stdio",
                 "status": "enabled", "tools": [{"name": "ping", "enabled": true}]}
            ]}
        });
        assert_eq!(
            from_runtime(&runtime, true),
            json!({"tools": [
                {"name": "read_file", "isCustom": false},
                {"name": "fixture.ping", "isCustom": true}
            ]})
        );
        assert_eq!(
            from_runtime(&runtime, false),
            json!({"tools": [
                {"name": "read_file", "isCustom": false},
                {"name": "shellx-cut.project_list", "isCustom": true},
                {"name": "fixture.ping", "isCustom": true}
            ]})
        );
    }

    #[test]
    fn cut_withdrawal_keeps_other_sources_that_share_its_name() {
        let runtime = json!({"mcp": {"sources": [
            {"name": "shellx-cut", "kind": "server", "transport": "stdio",
             "pluginName": "custom", "tools": [{"name": "from_plugin"}]},
            {"name": "shellx-cut", "kind": "server", "transport": "http",
             "tools": [{"name": "from_http"}]},
            {"name": "shellx-cut", "kind": "connector", "transport": "stdio",
             "tools": [{"name": "from_connector"}]}
        ]}});
        assert_eq!(
            from_runtime(&runtime, true),
            json!({"tools": [
                {"name": "shellx-cut.from_plugin", "isCustom": true},
                {"name": "shellx-cut.from_http", "isCustom": true},
                {"name": "shellx-cut.from_connector", "isCustom": true}
            ]})
        );
    }

    #[test]
    fn a_snapshot_without_tools_gives_an_empty_list() {
        for withdraw_verified_cut in [false, true] {
            assert_eq!(
                from_runtime(&json!({}), withdraw_verified_cut),
                json!({"tools": []})
            );
        }
    }
}
