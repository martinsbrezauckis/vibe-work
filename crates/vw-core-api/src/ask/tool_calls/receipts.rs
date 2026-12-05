//! Single-use decisions issued by the authenticated hook after permission is settled.
//! Binds owner, source/call, tool and input; the tool consumes the prepared action once, and only after the core saw
//! Vibe carry the receipt into a running call of the receipt's own chat (`announced`).
use super::announced::{self, Announcement, Origin};
use super::{Calls, Shared, ToolRule, Value, json, names};
use std::sync::Arc;
use std::time::Duration;
use vw_platform::sync::LockRecover;

#[path = "receipts_issue.rs"]
mod issuance;
#[cfg(test)]
pub(crate) use issuance::issue;
pub(crate) use issuance::issue_checked;

/// The refusal for a receipt no running Vibe call of its chat carries.
pub(crate) const NOT_STARTED_BY_VIBE: &str =
    "Not run: this tool call was not started by Vibe in this chat.";
/// How long the tool route waits for Vibe's report of a call; the tool server's request can overtake it.
const ANNOUNCE_WAIT: Duration = Duration::from_secs(3);
/// The wait between two reads of a session's history from Vibe.
const READ_AGAIN: Duration = Duration::from_millis(750);
/// How long a reported decision stays usable: Vibe's own limit for a session tool call. A call Vibe gave up on (its
/// tool server died, the request was dropped) cannot be completed later by whoever reads the decision from history.
const REPORTED_LIFETIME: Duration = Duration::from_secs(60);
/// How long a decision no Vibe call has reported stays usable. Vibe runs the hook before its own approval prompt, so a
/// call can wait on the person's answer there; a call Vibe skipped (a No on its prompt) is gone after this.
const UNREPORTED_LIFETIME: Duration = Duration::from_secs(30 * 60);
/// The live decisions one chat may hold: a chat that fills its own share leaves the other chats' tools working.
const PER_CHAT: usize = 1000;

pub(crate) type Execution =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, String>> + Send>>;
pub(super) struct Receipt {
    key: String,
    owner: String,
    source: String,
    call: String,
    tool: String,
    args: Value,
    prepared_args: Value,
    execution: Option<Execution>,
    /// Authority to check before unexecuted work or browser input retry.
    rule: Option<ToolRule>,
    stop: u64,
    /// Vibe's report of this receipt in a running call of its own source session (the first report counts), and when
    /// it arrived (`REPORTED_LIFETIME`).
    announced: Option<(Announcement, std::time::Instant)>,
    /// When the hook issued it (`UNREPORTED_LIFETIME`).
    issued: std::time::Instant,
}
fn clean(args: &Value) -> Result<Value, String> {
    let mut args = args
        .as_object()
        .ok_or("Tool input must be an object.")?
        .clone();
    args.remove(names::RECEIPT_FIELD);
    let mut args = Value::Object(args);
    whole_numbers(&mut args);
    Ok(args)
}
/// One spelling per JSON number: a whole number written as a float (`1793404800000.0`, as a JavaScript runtime may
/// send `Date.now()`) becomes the integer the other copy of the same input has, so the comparison sees one value.
/// Only exact whole numbers within 2^53 change; any other number keeps its spelling.
fn whole_numbers(value: &mut Value) {
    match value {
        Value::Number(number) if number.is_f64() => {
            const EXACT: f64 = 9_007_199_254_740_992.0;
            if let Some(float) = number
                .as_f64()
                .filter(|f| f.fract() == 0.0 && f.abs() <= EXACT)
            {
                #[allow(
                    clippy::cast_possible_truncation,
                    reason = "a whole number within 2^53 is exact"
                )]
                let whole = float as i64;
                *value = json!(whole);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(whole_numbers),
        Value::Object(fields) => fields.values_mut().for_each(whole_numbers),
        _ => {}
    }
}

fn save(shared: &Shared, receipt: Receipt) -> Result<(), String> {
    let calls = super::calls(shared).ok_or(vw_vocabulary::texts::AGENT_TOOLS_UNAVAILABLE)?;
    let mut pending = calls.transports.lock_or_recover();
    pending.retain(|r| {
        crate::stops::generation(shared, &r.owner) == r.stop
            && match &r.announced {
                Some((_, at)) => at.elapsed() <= REPORTED_LIFETIME,
                None => r.issued.elapsed() <= UNREPORTED_LIFETIME,
            }
    });
    if pending.iter().filter(|r| r.owner == receipt.owner).count() >= PER_CHAT {
        return Err("Too many tool calls are in progress.".into());
    }
    pending.push_back(receipt);
    Ok(())
}

/// Records Vibe's report of a receipt in a newly added running call entry (the pump, for every notification on a
/// chat's channel, before the store applies it). Lobby notifications and entries for another tool are ignored.
pub(crate) fn observe(
    shared: &Shared,
    channel: Option<crate::channels::ChannelKey>,
    method: &str,
    params: &Value,
) {
    let (Some(channel), Some(entry)) = (channel, announced::notification(method, params)) else {
        return;
    };
    let origin = Origin::Channel(channel);
    if let Some(calls) = super::calls(shared) {
        mark(calls, entry.receipt, entry.tool, entry.announcement(origin));
    }
}

/// Sets the announcement of the live receipt `key` once, when the report names its own tool and source session (a
/// report for another session cannot block the real one), and wakes the tool routes waiting for it.
fn mark(calls: &Calls, key: &str, tool: &str, announcement: Announcement) -> bool {
    let marked = calls
        .transports
        .lock_or_recover()
        .iter_mut()
        .find(|r| {
            r.key == key
                && r.tool == tool
                && r.source == announcement.session
                && r.announced.is_none()
        })
        .map(|receipt| {
            receipt.announced = Some((announcement, std::time::Instant::now()));
        })
        .is_some();
    if marked {
        calls.announced.notify_waiters();
    }
    marked
}

/// Debug-build test fixtures only: stands in for Vibe's report of `key` in its own source session, for direct tool
/// fixtures that call the hook and the tool route without a model. Never reachable from any route.
#[cfg(any(test, debug_assertions))]
pub(crate) fn announce_for_fixture(shared: &Shared, key: &str) -> bool {
    let Some(calls) = super::calls(shared) else {
        return false;
    };
    let found = calls
        .transports
        .lock_or_recover()
        .iter()
        .find(|r| r.key == key)
        .map(|r| (r.source.clone(), r.tool.clone()));
    found.is_some_and(|(source, tool)| {
        let announcement = Announcement::without_effect(&source, Origin::Fixture);
        mark(calls, key, &tool, announcement)
    })
}

/// Before the tool route consumes the receipt in `args`: waits a bounded time for Vibe's report of it, reading the
/// source session's history back from Vibe when no report is pushed (a subagent's calls are not pushed on its
/// parent's channel; a lost notification is read back the same way). `take` decides on what was seen.
pub(crate) async fn await_vibe_call(shared: &Arc<Shared>, caller: &str, args: &Value) {
    let Some(key) = args[names::RECEIPT_FIELD].as_str() else {
        return;
    };
    let Some(calls) = super::calls(shared) else {
        return;
    };
    let deadline = tokio::time::Instant::now() + ANNOUNCE_WAIT;
    let mut read = None;
    loop {
        let notified = calls.announced.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let state = calls
            .transports
            .lock_or_recover()
            .iter()
            .find(|r| r.key == key && r.owner == caller)
            .map(|r| (r.announced.is_some(), r.source.clone(), r.tool.clone()));
        let Some((false, source, tool)) = state else {
            // Unknown, used, another chat's or already reported: `take` answers.
            return;
        };
        // A child's history is read at once; a chat's own call is normally pushed before its tool request arrives.
        // Only the chat itself or a subagent the core's own record puts under it is ever read.
        let readable =
            || source == caller || crate::stop_tree::family(shared, caller).contains(&source);
        if (read.is_some() || source != caller) && readable() {
            let reply = tokio::time::timeout_at(
                deadline,
                shared.gate.call(
                    "session/read",
                    json!({"sessionId":source, "history":{"limit":50}}),
                    None,
                ),
            )
            .await;
            if let Ok(Ok(reply)) = reply
                && let Some(entry) = announced::in_history(&reply.result, &source, &tool, key)
            {
                mark(calls, key, &tool, entry.announcement(Origin::Read));
                return;
            }
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return;
        }
        let _ = tokio::time::timeout_at(deadline.min(now + READ_AGAIN), notified).await;
        read = Some(());
    }
}

fn index(
    pending: &std::collections::VecDeque<Receipt>,
    owner: &str,
    tool: &str,
    args: &Value,
) -> Result<usize, String> {
    let key = args[names::RECEIPT_FIELD]
        .as_str()
        .ok_or("This tool needs its pre-tool hook decision.")?;
    let index = pending
        .iter()
        .position(|r| r.key == key)
        .ok_or("Unknown or already used tool decision.")?;
    let receipt = &pending[index];
    let args = clean(args)?;
    if receipt.owner != owner || receipt.tool != tool || receipt.args != args {
        // Where the call differs from the decision (field paths only, never values), for the log.
        let mut fields = Vec::new();
        differing(&receipt.args, &args, String::new(), &mut fields);
        tracing::warn!(
            tool,
            same_owner = receipt.owner == owner,
            same_tool = receipt.tool == tool,
            ?fields,
            "tool decision does not match this call"
        );
        return Err("Tool decision does not match this call.".into());
    }
    Ok(index)
}

/// The JSON pointers where `a` and `b` differ (at most 8; a pointer that names no field: the value's type or
/// length differs there).
fn differing(decided: &Value, called: &Value, at: String, out: &mut Vec<String>) {
    if out.len() >= 8 || decided == called {
        return;
    }
    match (decided, called) {
        (Value::Object(before), Value::Object(after)) => {
            let added = after.keys().filter(|k| !before.contains_key(*k));
            for key in before.keys().chain(added) {
                let path = format!("{at}/{key}");
                match (before.get(key), after.get(key)) {
                    (Some(old), Some(new)) => differing(old, new, path, out),
                    _ => out.push(path),
                }
            }
        }
        (Value::Array(before), Value::Array(after)) if before.len() == after.len() => {
            for (i, (old, new)) in before.iter().zip(after).enumerate() {
                differing(old, new, format!("{at}/{i}"), out);
            }
        }
        _ => out.push(at),
    }
}
pub(super) fn verify(
    calls: &Calls,
    owner: &str,
    source: &str,
    callback_id: &str,
    tool: &str,
    args: &Value,
) -> Result<(), String> {
    let pending = calls.transports.lock_or_recover();
    let receipt = &pending[index(&pending, owner, tool, args)?];
    if receipt.source != source
        || !crate::one_ask::callback_matches_call(callback_id, &receipt.call)
    {
        return Err("This callback does not match its originating Vibe call.".into());
    }
    Ok(())
}
pub(crate) struct Prepared {
    pub(crate) execution: Option<Execution>,
    pub(crate) approved: bool,
    pub(crate) display: Option<crate::browser_receipt_projection::Ticket>,
}

pub(crate) fn take(
    shared: &Arc<Shared>,
    owner: &str,
    tool: &str,
    args: &mut Value,
) -> Result<Prepared, String> {
    let calls = super::calls(shared).ok_or(vw_vocabulary::texts::AGENT_TOOLS_UNAVAILABLE)?;
    let mut pending = calls.transports.lock_or_recover();
    let index = index(&pending, owner, tool, args)?;
    let receipt = pending.remove(index).ok_or("Tool decision already used.")?;
    drop(pending);
    // The final dispatch binding: only a call Vibe itself runs in this chat (or its own subagent) may use it. A refused
    // receipt is spent, so a forged one cannot be presented again.
    if !announced::started_by_vibe(
        receipt.announced.as_ref().map(|(seen, _)| seen),
        &receipt.owner,
        &receipt.source,
        shared.channels.key_of(&receipt.owner),
        || crate::stop_tree::family(shared, &receipt.owner).contains(&receipt.source),
    ) {
        tracing::warn!(
            tool = %receipt.tool,
            announced = receipt.announced.is_some(),
            "tool decision refused: no running Vibe call of its chat carries it"
        );
        return Err(NOT_STARTED_BY_VIBE.into());
    }
    super::receipts_wait::check(
        shared,
        &receipt.owner,
        &receipt.tool,
        receipt.announced.as_ref().map(|(_, at)| *at),
        REPORTED_LIFETIME,
    )?;
    if crate::stops::generation(shared, owner) != receipt.stop {
        return Err(crate::stops::APPROVAL_ENDED.into());
    }
    let display = receipt
        .announced
        .as_ref()
        .and_then(|(seen, _)| seen.browser_ticket(tool, args));
    *args = receipt.prepared_args.clone();
    let approved = crate::one_ask::of(shared)
        .is_some_and(|ledger| ledger.user_allowed(&receipt.source, &receipt.call));
    if super::browser_requests::tracked(tool) {
        return browser_execution(shared, receipt).map(|execution| Prepared {
            execution: Some(execution),
            approved,
            display,
        });
    }
    if let Some(rule) = receipt.rule {
        let shared = shared.clone();
        let execution = Box::pin(async move {
            super::person_policy::check_retained_ask(
                &shared,
                &receipt.owner,
                &receipt.source,
                &receipt.tool,
                &rule,
            )
            .await?;
            if crate::stops::generation(&shared, &receipt.owner) != receipt.stop {
                return Err(crate::stops::APPROVAL_ENDED.into());
            }
            let tools = shared
                .agent_tools
                .as_ref()
                .ok_or(vw_vocabulary::texts::AGENT_TOOLS_UNAVAILABLE)?;
            crate::agent_tools::call_prepared(
                &shared,
                tools,
                &receipt.owner,
                &receipt.tool,
                receipt.prepared_args,
            )
            .await
        });
        return Ok(Prepared {
            execution: Some(execution),
            approved,
            display,
        });
    }
    Ok(Prepared {
        execution: receipt.execution,
        approved,
        display,
    })
}

fn browser_execution(shared: &Arc<Shared>, receipt: Receipt) -> Result<Execution, String> {
    let tools = shared
        .agent_tools
        .as_ref()
        .ok_or(vw_vocabulary::texts::AGENT_TOOLS_UNAVAILABLE)?
        .clone();
    let guard = tools.tool_asks.browser_requests.running(
        (
            receipt.owner.clone(),
            receipt.source.clone(),
            receipt.call.clone(),
        ),
        &receipt.key,
    )?;
    let shared = Arc::downgrade(shared);
    Ok(Box::pin(async move {
        let shared = shared.upgrade().ok_or("Vibe Work closed.")?;
        // Cached receipts never preserve a mode that has since lost site-secret access.
        super::browser_requests::check_full(&shared, &receipt.owner, &receipt.tool, &receipt.args)?;
        let rule_check = receipt.rule.map(|rule| {
            super::receipt_browser_rule_check(
                Arc::downgrade(&shared),
                receipt.owner.clone(),
                receipt.source.clone(),
                rule,
            )
        });
        let answer = match receipt.execution {
            Some(execution) => {
                if let Some(check) = &rule_check {
                    match crate::agent_tools::check_browser_receipt_rule(check).await {
                        Ok(()) => execution.await,
                        Err(reason) => Err(reason),
                    }
                } else {
                    execution.await
                }
            }
            None => {
                crate::agent_tools::call_prepared_with_rule(
                    &shared,
                    &tools,
                    &receipt.owner,
                    &receipt.tool,
                    receipt.prepared_args,
                    rule_check,
                )
                .await
            }
        };
        if let Some(guard) = guard {
            guard.finish(&answer);
        }
        answer
    }))
}

#[cfg(test)]
#[path = "receipts_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "receipts_fresh_tests.rs"]
mod fresh_tests;

#[cfg(test)]
mod decline_tests {
    use super::*;
    #[tokio::test]
    async fn denying_a_tool_card_returns_the_decline_as_the_tool_result() {
        let f = crate::feature_test_core::Fixture::new().await;
        f.load("s", &f.root.join("project"), &[], false);
        let shared = &f.core.shared;
        shared
            .agent_tools
            .as_ref()
            .unwrap()
            .table
            .for_session("s")
            .unwrap();
        let owner = shared.clone();
        let task = tokio::spawn(async move {
            issue(
                &owner,
                &json!({"session_id":"s", "tool_call_id":"read-1",
            "tool_name":"mcp_vw.search", "tool_input":{"query":"needle"}}),
            )
            .await
        });
        let ask = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(ask) = f.core.asks().into_iter().next() {
                    break ask;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        super::super::answer_by(
            shared,
            crate::Origin::Ui,
            "s",
            ask.id.strip_prefix("callback:").unwrap(),
            &json!({"decision":{"type":"deny"}}),
            vw_ask::AnsweredBy::Person,
        )
        .unwrap();
        let decision = task.await.unwrap();
        assert!(
            decision.is_ok(),
            "the hook must retain a declined tool result: {decision:?}"
        );
        let mut args = decision.unwrap();
        assert!(announce_for_fixture(
            shared,
            args[names::RECEIPT_FIELD].as_str().unwrap()
        ));
        let result = take(shared, "s", "search", &mut args)
            .unwrap()
            .execution
            .expect("held refusal")
            .await;
        let result =
            result.expect("a refused call keeps its typed outcome in the ordinary MCP result");
        assert_eq!(
            result["vwMcpResult"]["_meta"]["vwAskOutcome"],
            json!({"type":"refused","by":"person","note":null})
        );
        assert_eq!(result["vwMcpResult"]["isError"], false);
        assert!(
            result["vwMcpResult"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("the user declined")
        );
        assert!(take(shared, "s", "search", &mut args).is_err());
        f.finish().await;
    }

    #[tokio::test]
    async fn stopping_a_tool_card_records_cancellation_instead_of_no() {
        let f = crate::feature_test_core::Fixture::new().await;
        f.load("s", &f.root.join("project"), &[], false);
        let shared = &f.core.shared;
        shared
            .agent_tools
            .as_ref()
            .unwrap()
            .table
            .for_session("s")
            .unwrap();
        let owner = shared.clone();
        let task = tokio::spawn(async move {
            issue(
                &owner,
                &json!({"session_id":"s","tool_call_id":"stop-1",
                "tool_name":"mcp_vw.search","tool_input":{"query":"needle"}}),
            )
            .await
        });
        let ask = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(ask) = f.core.asks().into_iter().next() {
                    break ask;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        super::super::answer_by(
            shared,
            crate::Origin::Ui,
            "s",
            ask.id.strip_prefix("callback:").unwrap(),
            &json!({"decision":{"type":"cancel_turn"}}),
            vw_ask::AnsweredBy::Person,
        )
        .unwrap();
        task.await.unwrap().unwrap();
        let mut state = json!({"history":[]});
        super::super::overlay(shared, "s", &mut state);
        let card = &state["history"][0];
        assert_eq!(card["vwAskOutcome"]["type"], "cancelled");
        assert_eq!(card["state"]["status"], "cancelled");
        assert_eq!(card["state"]["reason"], "the turn was stopped");
        f.finish().await;
    }

    /// Whoever holds the hook credential can mint a receipt naming any registered chat.
    /// PREDICT (before the fix): `take` accepts the minted receipt because owner, tool and input match, so the tool
    /// would run for a call Vibe never made; after the fix it answers `NOT_STARTED_BY_VIBE` and spends the receipt.
    #[tokio::test]
    async fn a_receipt_no_vibe_call_carries_is_refused_and_spent() {
        let f = crate::feature_test_core::Fixture::new().await;
        f.load("s", &f.root.join("project"), &[], false);
        let shared = &f.core.shared;
        shared
            .agent_tools
            .as_ref()
            .unwrap()
            .table
            .for_session("s")
            .unwrap();
        shared
            .access
            .observe_runtime("s", &json!({"activeAgent":{"name":"auto-approve"}}));
        let mut args = issue(
            shared,
            &json!({"session_id":"s", "tool_call_id":"forged-1",
            "tool_name":"mcp_vw.search", "tool_input":{"query":"needle"}}),
        )
        .await
        .unwrap();
        let mut again = args.clone();
        let refused = take(shared, "s", "search", &mut args).err();
        assert_eq!(refused.as_deref(), Some(NOT_STARTED_BY_VIBE));
        assert!(
            take(shared, "s", "search", &mut again)
                .err()
                .is_some_and(|e| e.contains("already used")),
            "a refused receipt is spent"
        );
        f.finish().await;
    }

    /// PREDICT: only a newly added running entry of the receipt's own tool, pushed on a channel, marks it; a lobby
    /// notification or another tool's entry does not. A marked receipt still needs the owner's live channel.
    #[tokio::test]
    async fn a_pushed_report_marks_only_its_own_tool_and_needs_the_owners_channel() {
        let f = crate::feature_test_core::Fixture::new().await;
        f.load("s", &f.root.join("project"), &[], false);
        let shared = &f.core.shared;
        shared
            .agent_tools
            .as_ref()
            .unwrap()
            .table
            .for_session("s")
            .unwrap();
        shared
            .access
            .observe_runtime("s", &json!({"activeAgent":{"name":"auto-approve"}}));
        let mut args = issue(
            shared,
            &json!({"session_id":"s", "tool_call_id":"call-1",
            "tool_name":"mcp_vw.search", "tool_input":{"query":"needle"}}),
        )
        .await
        .unwrap();
        let key = args[names::RECEIPT_FIELD].as_str().unwrap().to_owned();
        let added = |tool: &str| {
            json!({"sessionId":"s","entry":{"type":"effect","id":"e","sessionId":"s",
            "state":{"status":"running"},"detail":{"toolName":tool,"input":{"query":"needle","_vwReceipt":key}}}})
        };
        let announced = |shared: &Shared| {
            super::super::calls(shared)
                .unwrap()
                .transports
                .lock()
                .unwrap()
                .iter()
                .find(|r| r.key == key)
                .and_then(|r| r.announced.as_ref().map(|(seen, _)| seen.clone()))
        };
        observe(shared, None, "history/entryAdded", &added("mcp_vw.search"));
        observe(
            shared,
            Some((1, 1)),
            "history/entryAdded",
            &added("mcp_vw.secret_run"),
        );
        assert_eq!(announced(shared), None);
        observe(
            shared,
            Some((1, 1)),
            "history/entryAdded",
            &added("mcp_vw.search"),
        );
        assert_eq!(
            announced(shared),
            Some(Announcement::without_effect("s", Origin::Channel((1, 1))))
        );
        // This fixture's chat has no live channel, so no channel can be its own.
        assert_eq!(
            take(shared, "s", "search", &mut args).err().as_deref(),
            Some(NOT_STARTED_BY_VIBE)
        );
        f.finish().await;
    }
}
