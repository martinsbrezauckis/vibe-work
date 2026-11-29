//! Permission checks settle in the pre-tool hook; checked browser results and deferred actions are consumed once.
//! Uses existing tool policies and keeps prepared secret/browser actions inside the core.
use crate::{ask::tool_calls::receipts::Execution, core::Shared};
use serde_json::{Value, json};
use std::sync::Arc;
use vw_agent_tools::wire::tools as names;

pub(crate) async fn prepare(
    shared: &Arc<Shared>,
    owner: &str,
    source: &str,
    call: &str,
    tool: &str,
    args: &mut Value,
) -> Result<Option<Execution>, String> {
    if tool == names::PUSH {
        return super::push_tool::prepare(shared, owner, source, call, args)
            .await
            .map(Some);
    }
    // A browser hook may retain a checked receipt while awaiting consent; keep that future off the listener stack.
    Box::pin(prepare_inner(shared, owner, source, call, tool, args)).await
}

async fn prepare_inner(
    shared: &Arc<Shared>,
    owner: &str,
    source: &str,
    call: &str,
    tool: &str,
    args: &mut Value,
) -> Result<Option<Execution>, String> {
    let tools = shared.agent_tools.as_ref().ok_or("Tools unavailable.")?;
    #[cfg(feature = "video")]
    if tool == "video_frames" {
        return super::video_tools::prepare(shared, owner, source, call, args.clone()).map(Some);
    }
    // Without the Chrome package the check below refuses every Chrome tool with "not in this version" first.
    if tool == "chrome_execute" && shared.chrome_control.config.available() {
        let browser = crate::chrome_control::selected_browser(shared, owner, tool, args);
        crate::chrome_control::validate_execute_args(args, browser)?;
    }
    if tool == names::SECRET_CAPTURE_COMMAND {
        return super::secret_capture::prepare(shared, owner, args)
            .await
            .map(Some);
    }
    if tool == names::BROWSER_CAPTURE_SECRET {
        return super::vault_capture::prepare(shared, owner, args)
            .await
            .map(Some);
    }
    if tool == names::SECRET_RUN {
        return super::secret_run::prepare(shared, tools, owner, args)
            .await
            .map(Some);
    }
    if tool == names::DOCUMENT_READ && !super::document_consent::registered(shared, owner, args) {
        return super::document_consent::prepare(shared, owner, source, call, args)
            .await
            .map(Some);
    }
    if names::CHROME_TOOLS.contains(&tool) {
        if tool == "chrome_session"
            && args["action"] == "close_browser"
            && crate::chrome_control::chat_mode(shared, owner).as_deref() == Some("accept-edits")
        {
            return crate::chrome_control::prepare_close(shared, owner, source, call, args.clone())
                .await
                .map(Some);
        }
        let decision = crate::chrome_control::check_request(
            shared,
            &json!({"sessionId":source,"parentSessionId":owner,"toolName":format!("mcp_vw.{tool}"),"toolInput":args}),
        );
        if decision["decision"] != "allow" {
            return Err(decision["reason"]
                .as_str()
                .unwrap_or("Chrome was not allowed.")
                .into());
        }
    }
    if tool == "chrome_execute" && crate::chrome_control::read_consent_needed(shared, owner, args) {
        return crate::chrome_control::prepare_read(shared, owner, source, call, args.clone())
            .await
            .map(Some);
    }
    if tool == "chrome_execute"
        && crate::chrome_control::chat_mode(shared, owner).as_deref() == Some("accept-edits")
        && crate::chrome_control::interaction_checked(args)
    {
        return crate::chrome_control::prepare_interaction(
            shared,
            owner,
            source,
            call,
            args.clone(),
            None,
        )
        .await
        .map(Some);
    }
    if tool == "chrome_execute"
        && args["steps"].as_array().is_some_and(|steps| {
            crate::chrome_control::chat_mode(shared, owner).as_deref() == Some("accept-edits")
                || steps.iter().any(|step| {
                    ["auth.fill", "auth.basic"]
                        .contains(&step["action"].as_str().unwrap_or_default())
                        || crate::chrome_control::read_consent_needed(shared, owner, step)
                })
        })
    {
        return crate::chrome_control::prepare_batch(shared, owner, source, call, args.clone())
            .await
            .map(Some);
    }
    if tool == "chrome_execute"
        && ["auth.fill", "auth.basic"].contains(&args["action"].as_str().unwrap_or_default())
    {
        return crate::chrome_control::prepare_login(shared, owner, args.clone(), None)
            .await
            .map(Some);
    }
    if tool == names::BROWSER_ACT
        && let Some(execution) =
            super::browser_tools::prepare(shared, owner, source, call, args).await?
    {
        return Ok(Some(execution));
    }
    super::tools::guard_start(shared, owner, tool, args).await?;
    Ok(None)
}
