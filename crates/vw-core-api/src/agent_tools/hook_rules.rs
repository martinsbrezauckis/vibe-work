//! Hook-only person-rule check and workspace roots from the same session contexts as its reader.
//! Depends on the session store and process contexts; called by the authenticated tool server.

use std::sync::Arc;

use serde_json::{Value, json};
use vw_agent_tools::wire::tools as names;

use crate::core::Shared;

pub(super) async fn answer(
    shared: &Arc<Shared>,
    tool: &str,
    args: &Value,
) -> Result<Value, String> {
    if tool == names::TOOL_POLICY {
        crate::ask::tool_calls::person_rule_in_hook(shared, args).await?;
        return Ok(json!({"allowed": true}));
    }
    roots(shared, args)
}

fn roots(shared: &Shared, args: &Value) -> Result<Value, String> {
    let source = args["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256)
        .ok_or_else(|| "Not run: cannot check this chat's tool-rule roots.".to_owned())?;
    let owner = args["parentSessionId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256)
        .unwrap_or(source);
    let contexts = crate::processes::contexts(&shared.store);
    let roots = contexts
        .iter()
        .find(|context| context.session_id == source)
        .or_else(|| contexts.iter().find(|context| context.session_id == owner))
        .map(|context| context.folders.as_slice())
        .unwrap_or_default();
    Ok(json!({"roots": roots}))
}
