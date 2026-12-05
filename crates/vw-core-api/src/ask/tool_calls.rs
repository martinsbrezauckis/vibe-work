//! App-owned tool cards wait in the authenticated pre-tool hook.
//! The callback adapter answers Vibe's transport gate after that decision; tools consume it once.
use crate::{CommandResult, CoreError, CoreEvent, ErrorCode, Origin, core::Shared};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use vw_agent_tools::wire::tools as names;
use vw_ask::{AnsweredBy, Outcome, Scope};
use vw_platform::sync::LockRecover;

const PREFIX: &str = "vw-tool-";
pub(crate) const REVOKED_BROWSER_GRANT: &str = "Not run: this chat's browser permission was revoked while the batch was running. Ask the user to allow this browser action again before retrying.";
mod announced;
mod browser_requests;
pub(super) mod explicit_rules;
mod mcp_names;
mod never_projection;
pub(crate) use never_projection::{project_never, project_never_patch};
mod person_policy;
mod turn_sources;
#[cfg(test)]
mod turn_sources_tests;
pub(crate) use person_policy::{
    ToolRule, person_rule_in_hook, record_native_card_rule, settings_after_write,
    settings_before_write,
};
mod profile_choice;
mod queued_rules;
pub(crate) use queued_rules::{pending_browser_rule_check, receipt_browser_rule_check};
#[cfg(test)]
mod read_rules;
pub(crate) mod receipts;
mod receipts_wait;
#[cfg(test)]
mod receipts_wait_tests;
pub(crate) mod vault_save;
#[cfg(all(test, feature = "your-edge"))]
pub(crate) use profile_choice::open_browser_card_for_test;
use profile_choice::profile_answer;
pub(crate) use profile_choice::{
    ProfileChoice, browser_profile_waiting, cancel_browser_chat, cancel_browser_profile,
    choose_profile,
};
struct Call {
    session: String,
    entry: Value,
}
#[derive(Default)]
pub(crate) struct Calls {
    records: Mutex<VecDeque<Call>>,
    /// Parsed person tool rules for each chat context. A config write/reload clears this cache.
    rules: Mutex<explicit_rules::Cache>,
    // Kept for this core run, including closed/deleted chats; a stale reattach entry only costs a reload.
    turn_sources: Mutex<std::collections::BTreeMap<String, turn_sources::Snapshot>>,
    /// The profile the person picked on a browser profile card, by card id, until the held call takes it.
    picked: Mutex<std::collections::BTreeMap<String, String>>,
    /// The turn in which the person said No on a chat's browser profile card, by chat: that turn shows no other
    /// profile card (`choose_profile`).
    declined: Mutex<std::collections::BTreeMap<String, String>>,
    transports: Mutex<VecDeque<receipts::Receipt>>,
    /// Woken when the core sees Vibe carry a receipt into a call (`receipts::observe`).
    announced: tokio::sync::Notify,
    pub(crate) browser_requests: Arc<browser_requests::Ledger>,
}
fn calls(shared: &Shared) -> Option<&Calls> {
    shared.agent_tools.as_ref().map(|t| &t.tool_asks)
}
fn lock(calls: &Calls) -> std::sync::MutexGuard<'_, VecDeque<Call>> {
    calls.records.lock_or_recover()
}

pub(super) async fn claim_session_rule(
    shared: &Arc<Shared>,
    id: &str,
) -> Option<super::grants::Pending> {
    let mut pending = shared.ask_grants.claim(id)?;
    capture_claimed_rule(shared, &mut pending).await;
    Some(pending)
}

/// Capture the rule when the person chooses a session grant on a native card.
pub(super) async fn capture_claimed_rule(
    shared: &Arc<Shared>,
    pending: &mut super::grants::Pending,
) {
    let rule = person_policy::grant_rule(shared, pending, None).await;
    pending.set_person_rule(rule);
}

pub(crate) fn local(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// Tools whose own policy decides at hook time, without the generic access-mode card.
fn asks_inside(tool: &str, args: &Value) -> bool {
    matches!(
        tool,
        names::SECRET_RUN
            | names::PUSH
            | names::SESSION_STATUS
            | names::RENAME_CHAT
            | names::CONNECTORS_LIST
            | names::CONNECTOR_SUGGEST
            | names::ADDON_SUGGEST
            | names::SECRET_RUN_STATUS
            | names::PROPOSE_PROTECTED_CHANGE
            | names::PROTECTED_CHANGE_STATUS
            | names::BROWSER_CAPTURE_SECRET
            | names::DOCUMENT_READ
            | names::READ_ALOUD
            | names::USE_HEADLESS_BROWSER
    ) || tool == names::SECRET_CAPTURE_COMMAND
        || names::is_chrome(tool)
        || (tool == names::BROWSER_ACT
            && matches!(args["action"].as_str(), Some("fill" | "close_tab")))
}

/// Tools that skip the default Accept edits card. Explicit read and tool rules still apply.
/// Port/process queries retain their internal bookkeeping; browser reads may open, front or reload a page,
/// and captures save output. Preview resizing and handbook repairs keep their card.
fn accepts_edits(tool: &str, args: &Value) -> bool {
    match tool {
        names::PREVIEW_LIST
        | names::PREVIEW_CONSOLE
        | names::SEARCH
        | names::PROCESSES_LIST
        | names::PORT_LEASE
        | names::PANEL_READ
        | names::HANDBOOK_ANSWERS
        | names::BROWSER_READ
        | names::BROWSER_CAPTURE => true,
        names::HANDBOOK_CHECK => args.get("repair").is_none_or(Value::is_null),
        names::PREVIEW_SCREENSHOT => args.get("width").is_none_or(Value::is_null),
        _ => false,
    }
}

/// Whether the person set a stricter rule for `tool` in Vibe (`read_rules`); only the default card goes.
#[cfg(test)]
async fn stricter_rule(shared: &Arc<Shared>, owner: &str, tool: &str) -> bool {
    let mode = if matches!(
        tool,
        names::BROWSER_ACT | names::BROWSER_READ | names::BROWSER_CAPTURE
    ) {
        crate::chrome_control::chat_mode(shared, owner)
    } else {
        shared.access.remembered(owner)
    };
    let Some(policy) = mode else {
        return true;
    };
    let home = shared.instructions.own_home.clone();
    // The chat's folders as its tools see them; read without the folder guard's own refusal record (the tool's
    // run still checks them).
    let roots: Vec<std::path::PathBuf> = crate::processes::contexts(&shared.store)
        .into_iter()
        .find(|c| c.session_id == owner)
        .map(|c| c.folders)
        .unwrap_or_default();
    let agent = shared
        .store
        .runtime(owner)
        .and_then(|runtime| {
            runtime
                .pointer("/activeAgent/name")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            shared.store.view(owner).and_then(|view| {
                view.state
                    .pointer("/session/agent/name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
        });
    let tool = tool.to_owned();
    tokio::task::spawn_blocking(move || {
        read_rules::stricter(&home, &roots, &policy, agent.as_deref(), &tool)
    })
    .await
    .unwrap_or(true)
}

/// A successful config write or reload changes the meaning of a cached person rule for every open chat.
pub(crate) fn invalidate_person_rules(shared: &Shared) {
    if let Some(calls) = calls(shared) {
        calls.rules.lock_or_recover().clear();
    }
}

#[cfg(test)]
pub(crate) async fn permission(
    shared: &Arc<Shared>,
    owner: &str,
    source: &str,
    call: &str,
    tool: &str,
    args: &Value,
) -> Result<(), String> {
    permission_with_rule(shared, owner, source, call, tool, args)
        .await
        .map(|_| ())
}

/// Returns the rule settled for this exact invocation, if the tool is available.
pub(crate) async fn permission_with_rule(
    shared: &Arc<Shared>,
    owner: &str,
    source: &str,
    call: &str,
    tool: &str,
    args: &Value,
) -> Result<Option<person_policy::ToolRule>, String> {
    // An unavailable tool returns its reason through the call, without offering an approval card.
    if tool == "video_frames" && !vw_agent_tools::video::ENABLED {
        return Ok(None);
    }
    if matches!(
        tool,
        names::BROWSER_ACT | names::BROWSER_READ | names::BROWSER_CAPTURE
    ) {
        crate::browser_handover::check(shared, owner)?;
    }
    let mode = if matches!(
        tool,
        names::BROWSER_ACT | names::BROWSER_READ | names::BROWSER_CAPTURE
    ) {
        crate::chrome_control::chat_mode(shared, owner)
    } else {
        shared.access.remembered(owner)
    };
    if tool == names::BROWSER_ACT {
        vw_agent_tools::browser_input::validate(tool, args)?;
        crate::chrome_control::builtin_check_full(mode.as_deref(), args)?;
    }
    let rule = person_policy::settle_permission(shared, owner, source, call, tool, args).await?;
    // The authenticated hook settles the ordinary policy separately for every browser batch step.
    if tool == names::BROWSER_ACT && args.get("steps").is_some() {
        return Ok(Some(rule));
    }
    let browser_tier = (tool == names::BROWSER_ACT)
        .then(|| crate::chrome_control::builtin_approval_tier(mode.as_deref(), args))
        .flatten();
    let browser_write = browser_tier.is_some();
    let headless = mode.as_deref() != Some("auto-approve") && tool == names::USE_HEADLESS_BROWSER;
    if headless
        && shared
            .agent_tools
            .as_ref()
            .is_some_and(|tools| tools.on_demand.consented(owner))
    {
        return Ok(Some(rule));
    }
    // Several connected profiles and no default: the person picks this chat's profile before the open runs. The
    // pick waits here, in the authenticated hook, like every person card, so no tool timeout cuts it short.
    if tool == "chrome_session" && args["action"] == "open" {
        crate::chrome_control::ask_profile(shared, owner, args).await?;
    }
    if (asks_inside(tool, args) && !browser_write && !headless)
        || mode.as_deref() == Some("auto-approve")
    {
        return Ok(Some(rule));
    }
    if (accepts_edits(tool, args)
        || (tool == names::BROWSER_ACT && crate::chrome_control::builtin_accepts_edits(args)))
        && mode.as_deref() == Some("accept-edits")
        && !browser_write
        && !headless
    {
        return Ok(Some(rule));
    }
    if rule.is_ask() {
        if headless && let Some(tools) = &shared.agent_tools {
            tools.on_demand.allow(owner);
        }
        return Ok(Some(rule));
    }
    let mut detail = json!({"kind":"approval", "effect":{"kind":"tool", "toolName":format!("mcp_vw.{tool}"), "input":args}, "requiredPermissions":[]});
    if let Some(tier) = browser_tier {
        detail["vwBrowserTier"] = json!(tier as u8);
    }
    #[cfg(feature = "video")]
    let detail = if tool == "video_frames" {
        let request: vw_agent_tools::video::Request = serde_json::from_value(args.clone())
            .map_err(|e| {
                crate::video_projection::failure(&vw_video_types::Error::new(
                    vw_video_types::Code::InvalidRequest,
                    e,
                ))
                .1
            })?;
        let mut detail = detail;
        detail["effect"]["display"] = json!({"summary":request.preflight().map_err(|e| crate::video_projection::failure(&e).1)?});
        detail
    } else {
        detail
    };
    approve(shared, owner, source, call, detail).await?;
    if headless && let Some(tools) = &shared.agent_tools {
        tools.on_demand.allow(owner);
    }
    Ok(Some(rule))
}

pub(crate) async fn approve(
    shared: &Arc<Shared>,
    session: &str,
    source: &str,
    call: &str,
    detail: Value,
) -> Result<(), String> {
    approve_inner(shared, session, source, call, detail, false, false)
        .await
        .map(|_| ())
}

/// Returns the chat grant that authorized this call, so prepared work can stop if it is revoked.
pub(crate) async fn approve_grant(
    shared: &Arc<Shared>,
    session: &str,
    source: &str,
    call: &str,
    detail: Value,
) -> Result<Option<String>, String> {
    approve_inner(shared, session, source, call, detail, true, false).await
}

async fn approve_inner(
    shared: &Arc<Shared>,
    session: &str,
    source: &str,
    call: &str,
    detail: Value,
    require_grant: bool,
    person_rule: bool,
) -> Result<Option<String>, String> {
    let id = format!(
        "{PREFIX}{}",
        vw_agent_tools::credential::new_credential().map_err(|e| e.to_string())?
    );
    let mut entry = json!({"id":id, "sessionId":session, "callbackId":id,
        "type":"callback", "createdAt":shared.asks.now_ms(), "detail":detail,
        "vwSourceCallId":call, "vwToolAsk":true, "state":{"status":"open"}});
    if let Some(view) = shared.store.view(source) {
        entry["turnId"] = view.state["session"]["status"]["activeTurnId"].clone();
    }
    if source != session {
        entry["vwSourceSession"] = json!(source);
    }
    crate::edit_preview::project(shared, &mut entry);
    crate::chrome_control::project_approvals(shared, &mut entry);
    if let Some(grant) = (!person_rule)
        .then(|| shared.ask_grants.matching(session, &entry))
        .flatten()
    {
        shared
            .ask_grants
            .record_use(&grant.id, shared.asks.now_ms());
        shared.emit(super::grants::event(shared));
        carry_over(shared, session, &id, &entry);
        return Ok(Some(grant.id));
    }
    let stop = crate::stops::generation(shared, session);
    {
        let mut records = lock(calls(shared).ok_or(vw_vocabulary::texts::AGENT_TOOLS_UNAVAILABLE)?);
        make_room(shared, &mut records)?;
        records.push_back(Call {
            session: session.into(),
            entry: entry.clone(),
        });
    }
    let mut handle = super::callback_opened_at(shared, &entry, "approval", session, Some(stop))
        .ok_or(vw_vocabulary::texts::AGENT_PROMPT_UNAVAILABLE)?;
    handle.cancel_on_drop = true;
    shared.emit(CoreEvent::CallbackOpened {
        session_id: session.into(),
        callback_id: id.clone(),
        kind: "approval".into(),
        subagent: None,
    });
    changed(shared, session);
    let outcome = handle.closed().await;
    if let Some(call) = lock(calls(shared).ok_or(vw_vocabulary::texts::AGENT_TOOLS_UNAVAILABLE)?)
        .iter_mut()
        .find(|c| c.session == session && c.entry["id"] == id)
    {
        settle_card(&mut call.entry, &outcome);
    }
    changed(shared, session);
    if !matches!(outcome, Outcome::Allowed { .. }) {
        return Err(vw_ask::agent_text(&outcome, "this tool call"));
    }
    if crate::stops::generation(shared, session) != stop {
        return Err(crate::stops::APPROVAL_ENDED.into());
    }
    if let Some(ledger) = crate::one_ask::of(shared) {
        ledger.note_allowed(&[source, session], call);
    }
    carry_over(shared, session, &id, &entry);
    if matches!(
        outcome,
        Outcome::Allowed {
            scope: Scope::Session,
            ..
        }
    ) {
        let grant = shared
            .ask_grants
            .matching(session, &entry)
            .map(|grant| grant.id);
        if require_grant && grant.is_none() {
            return Err(REVOKED_BROWSER_GRANT.to_owned());
        }
        Ok(grant)
    } else {
        Ok(None)
    }
}

fn carry_over(shared: &Shared, session: &str, id: &str, entry: &Value) {
    if let Some(ledger) = crate::one_ask::of(shared) {
        ledger.card_opened(entry);
        ledger.card_answered(session, id, &crate::one_ask::approve_once(), Origin::Ui);
    }
}

/// Only the authenticated hook can approve a call. Children inherit it in pinned Vibe.
pub(crate) fn dispatch_transport(shared: &Arc<Shared>, entry: &Value, owner: &str) -> bool {
    let Some(tool) = entry["detail"]["effect"]["toolName"]
        .as_str()
        .and_then(|n| n.strip_prefix("mcp_vw."))
    else {
        return false;
    };
    if entry["detail"]["kind"] != "approval" {
        return false;
    }
    let result = calls(shared)
        .ok_or(vw_vocabulary::texts::AGENT_TOOLS_UNAVAILABLE.to_owned())
        .and_then(|calls| {
            receipts::verify(
                calls,
                owner,
                entry["sessionId"].as_str().unwrap_or_default(),
                entry["id"].as_str().unwrap_or_default(),
                tool,
                &entry["detail"]["effect"]["input"],
            )
        });
    let output = match result {
        Ok(()) => json!({"type":"approval","decision":{"type":"approve"}}),
        Err(reason) => json!({"type":"approval","decision":{"type":"deny"},"feedback":reason}),
    };
    let shared = shared.clone();
    let session = entry["sessionId"].as_str().unwrap_or_default().to_owned();
    let id = entry["id"].as_str().unwrap_or_default().to_owned();
    tokio::spawn(answer_transport(shared, session, id, output));
    true
}

pub(crate) async fn answer_transport(
    shared: Arc<Shared>,
    session: String,
    id: String,
    output: Value,
) {
    let _admission = shared.supervisor.admission().await;
    if let Err(problem) = shared.gate.answer_callback(&session, &id, output).await {
        tracing::warn!(reason = %problem, "MCP transport approval not confirmed");
    }
}

/// Answer an app card after reserving the winning choice and sampling its rule.
pub(crate) async fn answer_by_async(
    shared: &Arc<Shared>,
    origin: Origin,
    session: &str,
    id: &str,
    output: &Value,
    by: AnsweredBy,
) -> Result<CommandResult, CoreError> {
    if vault_save::is_card(shared, session, id) {
        return vault_save::answer(shared, origin, session, id, output, by);
    }
    let prepared = prepare_answer(shared, origin, session, id, output, by)?;
    let mut pending = (prepared.scope == Some(Scope::Session))
        .then(|| shared.ask_grants.claim(id))
        .flatten();
    if let Some(pending) = &mut pending {
        let source = prepared.entry["vwSourceSession"].as_str();
        let rule = person_policy::grant_rule(shared, pending, source).await;
        pending.set_person_rule(rule);
        #[cfg(test)]
        if session == "receipt-race" {
            rule_grant_tests::RECEIPT_READY.notify_one();
            rule_grant_tests::RECEIPT_CONTINUE.notified().await;
        }
        #[cfg(test)]
        if session == "lifetime-app" {
            lifetime_tests::READY.notify_one();
            lifetime_tests::CONTINUE.notified().await;
        }
        #[cfg(test)]
        if session == "renew" && renew_tests::PAUSE.swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            renew_tests::READY.notify_one();
            renew_tests::CONTINUE.notified().await;
        }
    }
    finish_answer(shared, origin, session, id, by, prepared, pending)
}

// Existing direct-answer fixtures exercise the same reservation and settlement without a rule read.
#[cfg(test)]
pub(crate) fn answer_by(
    shared: &Arc<Shared>,
    origin: Origin,
    session: &str,
    id: &str,
    output: &Value,
    by: AnsweredBy,
) -> Result<CommandResult, CoreError> {
    if vault_save::is_card(shared, session, id) {
        return vault_save::answer(shared, origin, session, id, output, by);
    }
    let prepared = prepare_answer(shared, origin, session, id, output, by)?;
    let pending = (prepared.scope == Some(Scope::Session))
        .then(|| shared.ask_grants.claim(id))
        .flatten();
    finish_answer(shared, origin, session, id, by, prepared, pending)
}

struct PreparedAnswer {
    entry: Value,
    picked: Option<String>,
    scope: Option<Scope>,
    outcome: Outcome,
    delivery: super::service::Delivery,
}

fn prepare_answer(
    shared: &Arc<Shared>,
    origin: Origin,
    session: &str,
    id: &str,
    output: &Value,
    by: AnsweredBy,
) -> Result<PreparedAnswer, CoreError> {
    let refused = || {
        CoreError::new(
            ErrorCode::CallbackRefused,
            "This permission is no longer open.",
        )
    };
    let Some(calls) = calls(shared) else {
        return Err(refused());
    };
    let Some(entry) = lock(calls)
        .iter()
        .find(|c| c.session == session && c.entry["id"] == id)
        .map(|c| c.entry.clone())
    else {
        return Err(refused());
    };
    if entry["detail"]["effect"]["kind"] == "browserProfile"
        && crate::command_origin::debug_api_acts(shared, origin)
    {
        // As for the selectProfile command: an account choice is the person's own, never the Debug API's.
        return Err(CoreError::new(
            ErrorCode::CallbackRefused,
            "Choosing this chat's browser profile requires the user. Ask the user to pick it on the card.",
        ));
    }
    let picked = profile_answer(&entry, output)?;
    let ask_id = format!("callback:{id}");
    let scope = match output["decision"]["type"].as_str() {
        Some("approve") => Some(Scope::Once),
        Some("approve_for_session")
            if shared
                .asks
                .get(&ask_id)
                .is_some_and(|a| a.offers.contains(&vw_ask::Choice::Session)) =>
        {
            Some(Scope::Session)
        }
        Some("deny" | "cancel_turn") => None,
        _ => {
            return Err(CoreError::new(
                ErrorCode::CallbackRefused,
                "This answer is not offered.",
            ));
        }
    };
    let outcome = if output["decision"]["type"] == "cancel_turn" {
        Outcome::Cancelled {
            reason: "the turn was stopped".into(),
        }
    } else {
        scope.map_or_else(
            || {
                super::refused(
                    by,
                    output["feedback"].as_str().map(super::service::scrub_note),
                )
            },
            |scope| super::allowed(by, scope),
        )
    };
    let delivery = shared.asks.reserve(&ask_id, by).ok_or_else(refused)?;
    Ok(PreparedAnswer {
        entry,
        picked,
        scope,
        outcome,
        delivery,
    })
}

fn finish_answer(
    shared: &Arc<Shared>,
    origin: Origin,
    session: &str,
    id: &str,
    by: AnsweredBy,
    prepared: PreparedAnswer,
    pending: Option<super::grants::Pending>,
) -> Result<CommandResult, CoreError> {
    let PreparedAnswer {
        picked,
        scope,
        outcome,
        delivery,
        ..
    } = prepared;
    let calls = calls(shared).ok_or_else(|| {
        CoreError::new(
            ErrorCode::CallbackRefused,
            "This permission is no longer open.",
        )
    })?;
    // Kept only once this answer holds the card, so a refused second answer cannot replace the pick.
    if let Some(profile) = picked {
        if let Some(call) = lock(calls)
            .iter_mut()
            .find(|c| c.session == session && c.entry["id"] == id)
        {
            call.entry["detail"]["effect"]["picked"] = Value::String(profile.clone());
        }
        calls
            .picked
            .lock_or_recover()
            .insert(id.to_owned(), profile);
    }
    // A No releases the held hook with the declined result (`approve`); the turn goes on.
    // Publish attribution before the receipt can make an audit row visible.
    shared.emit(CoreEvent::CallbackAnswered {
        session_id: session.into(),
        callback_id: id.into(),
        origin,
    });
    let outcome = if scope == Some(Scope::Session) {
        super::grant_answer::finish(shared, session, pending, by)
    } else {
        outcome
    };
    delivery.confirmed(outcome);
    shared.ask_grants.forget_callback(id);
    changed(shared, session);
    Ok(CommandResult::Reply {
        result: Value::Null,
        client_user_message_id: None,
        user_entry_ids: Vec::new(),
    })
}

/// Retain the confirmed outcome with the card, including after the bounded ask registry forgets it.
fn settle_card(entry: &mut Value, outcome: &Outcome) {
    entry["vwAskOutcome"] = json!(outcome);
    entry["state"] = match outcome {
        Outcome::Cancelled { reason } => json!({"status":"cancelled", "reason":reason}),
        Outcome::AnswerNotConfirmed { .. } => {
            json!({"status":"cancelled", "reason":"Answer not confirmed"})
        }
        _ => json!({"status":"answered","output":{"type":"approval","decision":{"type":
            if matches!(outcome, Outcome::Allowed { .. }) { "approve" } else { "deny" }}}}),
    };
}

pub(crate) fn overlay(shared: &Shared, session: &str, state: &mut Value) {
    let Some(calls) = calls(shared) else { return };
    let Some(history) = state["history"].as_array_mut() else {
        return;
    };
    history.retain(|entry| entry["vwToolAsk"] != true);
    for call in lock(calls).iter().filter(|c| c.session == session) {
        let mut entry = call.entry.clone();
        let id = entry["id"].as_str().unwrap_or_default();
        if let Some(record) = shared.asks.outcome(&format!("callback:{id}")) {
            settle_card(&mut entry, &record.outcome);
        }
        let next = history
            .iter()
            .position(|e| e["createdAt"].as_u64() > entry["createdAt"].as_u64());
        history.insert(next.unwrap_or(history.len()), entry);
    }
    if let Some(tools) = &shared.agent_tools {
        tools.pushes.overlay(session, state);
    }
}
pub(crate) fn changed(shared: &Shared, session: &str) {
    if let Ok(snapshot) = crate::sessions::snapshot(shared, session) {
        shared.emit(CoreEvent::Snapshot { snapshot });
    }
}

/// App-owned cards are also visible through the existing callback listing used by the Debug API.
pub(crate) fn open(shared: &Shared) -> Vec<crate::CallbackInfo> {
    let Some(calls) = calls(shared) else {
        return Vec::new();
    };
    lock(calls)
        .iter()
        .filter_map(|c| {
            let id = c.entry["id"].as_str()?;
            (shared.asks.get(&format!("callback:{id}")).is_some()).then(|| crate::CallbackInfo {
                callback_id: id.into(),
                session_id: c.session.clone(),
                kind: "approval".into(),
            })
        })
        .collect()
}

fn make_room(shared: &Shared, records: &mut VecDeque<Call>) -> Result<(), String> {
    while records.len() >= 500 {
        let index = records
            .iter()
            .position(|c| {
                shared
                    .asks
                    .get(&format!(
                        "callback:{}",
                        c.entry["id"].as_str().unwrap_or_default()
                    ))
                    .is_none()
            })
            .ok_or(vw_vocabulary::texts::AGENT_PROMPT_LIMIT)?;
        records.remove(index);
    }
    Ok(())
}
#[cfg(test)]
#[path = "tool_calls_browser_rule_tests.rs"]
mod browser_rule_tests;

#[cfg(test)]
#[path = "tool_calls_renew_tests.rs"]
mod renew_tests;

#[cfg(test)]
#[path = "tool_calls_context_tests.rs"]
mod context_tests;

#[cfg(test)]
#[path = "tool_calls_race_tests.rs"]
mod race_tests;

#[cfg(test)]
#[path = "tool_calls_rule_grant_tests.rs"]
mod rule_grant_tests;

#[cfg(test)]
#[path = "tool_calls_lifetime_tests.rs"]
mod lifetime_tests;

#[cfg(test)]
#[path = "tool_calls_transport_tests.rs"]
mod transport_tests;

#[cfg(test)]
#[path = "tool_calls_cap_tests.rs"]
mod cap_tests;

#[cfg(test)]
#[path = "tool_calls_read_tests.rs"]
mod read_tests;

#[cfg(test)]
#[path = "tool_calls_suggestion_tests.rs"]
mod suggestion_tests;

#[cfg(test)]
#[test]
fn own_chat_rename_does_not_open_a_generic_approval_card() {
    assert!(asks_inside(
        "rename_chat",
        &json!({"title":"Dashboard planning"})
    ));
}
