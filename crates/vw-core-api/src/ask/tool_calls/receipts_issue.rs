//! Issues a single-use receipt after rechecking the hook's authority at every preparation boundary.

use std::sync::Arc;

use super::super::{browser_requests, permission_with_rule};
use super::{Execution, Receipt, Shared, Value, clean, json, names, save};
use crate::{approval_notice::Observation, paused_tools_gate};

fn hook_call_fields(payload: &Value) -> Result<(&str, &str, &str, &str), String> {
    let field = |key: &str| {
        payload[key]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or_else(|| format!("Missing or invalid {key}."))
    };
    let (source, call) = (field("session_id")?, field("tool_call_id")?);
    let owner = crate::agent_tools::hook_rules::parent_session_id(
        payload,
        "parent_session_id",
        source,
        "Missing or invalid parent_session_id.",
    )?;
    let tool = field("tool_name")?
        .strip_prefix("mcp_vw.")
        .ok_or("Not a Vibe Work tool.")?;
    Ok((source, call, owner, tool))
}

#[cfg(test)]
pub(crate) async fn issue(shared: &Arc<Shared>, payload: &Value) -> Result<Value, String> {
    issue_checked(shared, payload, None).await
}

/// Only the hook credential reaches this route; model arguments cannot supply the source or call.
pub(crate) async fn issue_checked(
    shared: &Arc<Shared>,
    payload: &Value,
    admission: Option<&crate::stops::HookAdmission>,
) -> Result<Value, String> {
    let check = || admission.map_or(Ok(()), |admission| admission.check(shared));
    let (source, call, owner, tool) = hook_call_fields(payload)?;
    let mut args = clean(&payload["tool_input"])?;
    let tools = shared
        .agent_tools
        .as_ref()
        .ok_or("Tools are unavailable.")?;
    if !tools.table.has_session(owner) {
        return Err("The originating chat is not registered.".into());
    }
    let stop = paused_tools_gate::receipt(shared, owner, tool, &args, Some((source, call))).await?;
    check()?;
    let mut reservation = None;
    let mut replay = None;
    match browser_requests::admit(shared, owner, source, call, tool, &args)? {
        Some(browser_requests::Admission::New(guard)) => reservation = Some(guard),
        Some(browser_requests::Admission::Issued(key)) => {
            args[names::RECEIPT_FIELD] = json!(key);
            return Ok(args);
        }
        Some(browser_requests::Admission::Finished(answer)) => replay = Some(answer),
        None => {}
    }
    // Resolve a restart before opening its card and retain that exact launch in the one-use receipt.
    let restart = (tool == names::PROCESS_RESTART)
        .then(|| crate::agent_tools::restart_launch(shared, tools, owner, &args))
        .transpose()?;
    let mut prepared_args = args.clone();
    if let Some(launch) = &restart {
        prepared_args["command"] = json!(launch.command);
        prepared_args["cwd"] = json!(launch.cwd);
        prepared_args["port"] = json!(launch.port);
    }
    // The tool's own refusal (a vault Deny, a login-fill Cancel, a missing program) answers the agent as the
    // tool's result: inside run_typescript, Vibe shows a hook denial only as a generic skip, and the agent
    // retried the call. A No in a Vibe Work prompt asked here (the document card, a Chrome card, the vault window)
    // is such a refusal too: the hook answers with a decision whose tool call returns `vw_ask::DECLINED` and runs
    // nothing, and the turn goes on. A No that stopped the turn stays a denial with its own text.
    // A finished browser request replays its retained answer: no second card, no repeated input.
    let mut retained_rule = None;
    let (prepared, shown) = if let Some(answer) = replay {
        let replayed = Box::pin(std::future::ready(browser_requests::replay(answer)));
        (Ok(Some(replayed as Execution)), Observation::default())
    } else {
        crate::approval_notice::observe(async {
            let rule =
                permission_with_rule(shared, owner, source, call, tool, &prepared_args).await?;
            check()?;
            let action =
                crate::agent_tools::prepare(shared, owner, source, call, tool, &mut prepared_args)
                    .await?;
            // A batch is already executed by prepare; its retained answer must not be reclassified afterward.
            let browser_action = tool == names::BROWSER_ACT && prepared_args.get("steps").is_none();
            let unexecuted = !browser_requests::tracked(tool) && action.is_none();
            retained_rule = (browser_action || unexecuted).then_some(rule).flatten();
            Ok::<_, String>(action)
        })
        .await
    };
    check()?;
    let execution = match prepared {
        Ok(execution) => execution,
        Err(refusal) if crate::stops::generation(shared, owner) != stop => {
            if let Some(guard) = reservation.take() {
                guard.finish(&Err(refusal.clone()));
            }
            return Err(refusal);
        }
        Err(refusal) => Some(Box::pin(std::future::ready(shown.refusal(refusal))) as Execution),
    };
    if shown.approved {
        tools.one_ask.note_allowed(&[source, owner], call);
    }
    if let Some(launch) = restart {
        prepared_args["_vwRestart"] = json!(launch);
    }
    if crate::stops::generation(shared, owner) != stop {
        return Err(crate::stops::APPROVAL_ENDED.into());
    }
    let key = vw_agent_tools::credential::new_credential().map_err(|e| e.to_string())?;
    save(
        shared,
        Receipt {
            key: key.clone(),
            owner: owner.into(),
            source: source.into(),
            call: call.into(),
            tool: tool.into(),
            args: args.clone(),
            prepared_args,
            execution,
            rule: retained_rule,
            stop,
            announced: None,
            issued: std::time::Instant::now(),
        },
    )?;
    if let Some(guard) = reservation {
        guard.issued(key.clone());
    }
    #[cfg(feature = "video")]
    if tool == "video_frames" {
        // Vibe's effect entry carries this receipt, not the hook's call id: the saved frames are found by it.
        tools.video_history.bind_receipt(source, call, &key);
    }
    args[names::RECEIPT_FIELD] = json!(key);
    Ok(args)
}
