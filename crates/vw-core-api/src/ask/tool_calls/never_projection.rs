//! Normalizes person-facing Never outcomes for Vibe Work's own tool effects.
use serde_json::{Value, json};

use super::person_policy::never_reason;

/// Project Never refusals from native approval and app-owned MCP tool replies.
pub(crate) fn project_never(value: &mut Value) {
    fn state(value: &mut Value, tool: Option<&str>) {
        if let Some(tool) = tool
            && project_wrapped_never(value, tool)
        {
            return;
        }
        let Some(upstream) = value["error"]["message"].as_str() else {
            return;
        };
        let Some(name) = upstream
            .strip_prefix("Tool 'vw_")
            .and_then(|text| text.strip_suffix("' is permanently disabled"))
            .filter(|name| vw_agent_tools::wire::tools::SESSION_TOOLS.contains(name))
        else {
            return;
        };
        let configured = format!("mcp_vw.{name}");
        if value["approvalSource"] != "never"
            || value["error"]["code"] != "tool_denied"
            || tool.is_some_and(|tool| tool != configured)
        {
            return;
        }
        let upstream = upstream.to_owned();
        rewrite_reason(value, &upstream, &never_reason(&configured, false));
    }
    if value["type"] == "effect" {
        let tool = value["detail"]["toolName"].as_str().map(str::to_owned);
        if let Some(tool) = tool.filter(|tool| tool.starts_with("mcp_vw."))
            && let Some(body) = value.get_mut("state")
        {
            state(body, Some(&tool));
        }
        return;
    }
    if value["path"] == "/state" {
        if let Some(body) = value.get_mut("value") {
            state(body, None);
        }
        return;
    }
    match value {
        Value::Array(items) => items.iter_mut().for_each(project_never),
        Value::Object(fields) => {
            // Only protocol containers: a tool's inputs and outputs remain verbatim.
            for key in ["state", "history", "entries", "items", "entry", "patch"] {
                if let Some(body) = fields.get_mut(key) {
                    project_never(body);
                }
            }
        }
        _ => {}
    }
}

fn rewrite_reason(state: &mut Value, before: &str, reason: &str) {
    for pointer in [
        "/error/message",
        "/output/error/message",
        "/display/message",
    ] {
        if let Some(message) = state.pointer_mut(pointer)
            && message.as_str() == Some(before)
        {
            *message = json!(reason);
        }
    }
    state["outputText"] = json!(reason);
}

fn wrapped_failure(state: &Value) -> bool {
    state["status"] == "failed"
        && state["approvalSource"] == "bypass"
        && state["approvalType"] == "always"
        && state["decision"] == "execute"
        && state["error"]["code"] == "mcp_tool_error"
        && state["output"]["type"] == "failure"
        && state["output"]["error"]["code"] == "mcp_tool_error"
}

fn project_wrapped_never(state: &mut Value, tool: &str) -> bool {
    if !wrapped_failure(state)
        || !tool
            .strip_prefix("mcp_vw.")
            .is_some_and(|name| vw_agent_tools::wire::tools::SESSION_TOOLS.contains(&name))
    {
        return false;
    }
    // The app sends its exact policy sentence through an MCP failure to retain it inside
    // run_typescript. Match only that sentence for this own tool, including saved older replies.
    let reason = never_reason(tool, false);
    let original = match state["error"]["message"].as_str() {
        Some(text) if text == reason => reason.clone(),
        Some(text) if text == format!("Not run: your rule for {tool} says Never.") => {
            text.to_owned()
        }
        _ => return false,
    };
    if state["output"]["error"]["message"] != original
        || state
            .pointer("/output/content/0/text")
            .and_then(Value::as_str)
            != Some(&original)
    {
        return false;
    }
    rewrite_reason(state, &original, &reason);
    state["error"]["code"] = json!("tool_denied");
    state["output"]["error"]["code"] = json!("tool_denied");
    for (field, value) in [
        ("decision", "skip"),
        ("approvalType", "never"),
        ("approvalSource", "never"),
    ] {
        state[field] = json!(value);
        if let Some(approval) = state
            .pointer_mut("/output/_meta/approval")
            .and_then(Value::as_object_mut)
        {
            approval.insert(field.into(), json!(value));
        }
    }
    true
}

/// Append a projected state to the very patch that produced the failed tool effect.
/// The store supplies its own post-image for both whole-state and fieldwise patches.
pub(crate) fn project_never_patch(entry: &Value, patch: &mut Vec<Value>) {
    if let Some(tool) = entry.pointer("/detail/toolName").and_then(Value::as_str)
        && let Some(state) = entry.get("state").filter(|state| wrapped_failure(state))
    {
        let mut state = state.clone();
        if project_wrapped_never(&mut state, tool) {
            patch.push(json!({"op":"replace", "path":"/state", "value":state}));
        }
    }
}
