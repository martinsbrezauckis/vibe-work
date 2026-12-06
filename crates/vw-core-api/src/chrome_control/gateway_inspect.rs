//! Grouped inspection through the ordinary checked gateway (one helper call per group of tabs, one answer for each
//! tab), including Stop and chat lease rechecks.
use super::{Arc, Shared, Value, json};
use std::collections::BTreeSet;
use std::time::Duration;

/// Only an entirely valid, ordinary multi-tab request is answered tab by tab; invalid inputs keep the helper's existing
/// refusal.
pub(super) fn eligible(tool: &str, args: &Value, previous: Option<&str>) -> bool {
    if tool != "chrome_execute" || args["action"] != "tabs.inspect_other" || previous.is_some() {
        return false;
    }
    if args.as_object().is_none_or(|o| {
        o.keys()
            .any(|k| !["sessionId", "action", "args"].contains(&k.as_str()))
    }) || args["args"]
        .as_object()
        .is_none_or(|o| o.len() != 1 || !o.contains_key("tabIds"))
    {
        return false;
    }
    let Some(ids) = args["args"]["tabIds"].as_array() else {
        return false;
    };
    let mut unique = BTreeSet::new();
    (2..=100).contains(&ids.len())
        && ids.iter().all(|id| {
            id.as_u64()
                .is_some_and(|n| n <= 2_147_483_647 && unique.insert(n))
        })
}

/// Why one tab was not inspected, as one of the kinds in [`reason_descriptions`]. Only typed values choose it: the
/// receipt's `status` and the core's own `error` (the helper's broker-failure marker, or a code of the closed list
/// that `content::mark` maps to a fixed message). `untrustedPageContent` is never read: it holds the helper's whole
/// answer, whatever fields a page reached in it, so a code there must not choose the app's reason.
fn reason(status: &str, body: &Value) -> &'static str {
    if status == "unknown" {
        return "UNKNOWN";
    }
    match body["error"]["code"].as_str().unwrap_or_default() {
        "TARGET_CLOSED" | "window_closed" => "TARGET_CLOSED",
        "ADAPTER_DISCONNECTED" | "TRANSPORT_LOST" | "OWNER_REQUIRED" => "DISCONNECTED",
        "PERSON_PAUSED" => "PAUSED",
        // The chat's browser session was not active (Stop pressed, or its start not confirmed): not a paused tab.
        "CONTROL_SUSPENDED" => "NOT_RUNNING",
        "ACTION_TIMEOUT" | "timeout" | "OUTCOME_UNKNOWN" => "UNKNOWN",
        "BUSY" | "TAB_BUSY" | "OPERATION_BUSY" | "busy" => "BUSY",
        _ => "UNAVAILABLE",
    }
}

/// What the agent reads for each kind of [`reason`].
fn reason_descriptions() -> Value {
    json!({
        "TARGET_CLOSED":"The tab was closed.",
        "UNAVAILABLE":"The tab is unavailable or outside this chat; inspect its details for the browser's reason.",
        "DISCONNECTED":"The browser connection is unavailable.",
        "PAUSED":"Browser control is paused.",
        "NOT_RUNNING":vw_vocabulary::texts::BROWSER_NOT_RUNNING_CALL,
        "BUSY":"The tab is busy. Try again when the current action has finished.",
        "UNKNOWN":"The inspection outcome is unknown.",
        "STOPPED":"The inspection stopped before this tab was inspected.",
    })
}

/// The most tabs the helper answers in one call.
const GROUP: usize = 32;

/// The row of one tab when the helper's one answer for its group failed, or did not say more than that: the answer's own
/// status, with the kind of reason only the receipt's status and the core's own error choose (see [`reason`]).
fn answer_item(answer: &Value) -> Value {
    let body = &answer["vwMcpResult"]["structuredContent"];
    let mut item = json!({});
    // A copied adapter diagnostic can select wording, not the receipt's outcome. Only MCP/core errors and the broker's
    // provenance marker override an explicit receipt status.
    let core_error = body.get("untrustedPageContent").is_none() && !body["error"].is_null();
    let status = if answer["vwMcpResult"]["isError"] == true
        || body["brokerFailure"] == true
        || core_error
    {
        "failed"
    } else {
        body["status"].as_str().unwrap_or("failed")
    };
    item["status"] = json!(status);
    if status != "completed" {
        item["reason"] = json!(reason(status, body));
    }
    if let Some(content) = body.get("untrustedPageContent") {
        item["untrustedPageContent"] = content.clone();
    } else if let Some(error) = body.get("error") {
        item["untrustedPageContent"] = json!({"error":error});
    }
    if let Some(guard) = body.get("promptGuard") {
        item["promptGuard"] = guard.clone();
    }
    item
}

/// The rows of one group of tabs from the helper's one answer. A completed answer that lists tabs accounts for every
/// requested tab: a record (`data.tabs`), a refusal the helper made itself (`refusedTabs`, a field of the helper beside
/// `data`, like `hostError`: its code may choose the kind), or a failure of the browser for that tab (`data.unavailable`,
/// inside the browser's own data: only the closed list the core maps itself chooses the kind). Any other answer is the
/// answer for each tab of the group.
fn rows(answer: &Value, group: &[Value]) -> Vec<(Value, Value)> {
    let whole = answer_item(answer);
    let payload = &whole["untrustedPageContent"];
    let Some(tabs) = payload["data"]["tabs"]
        .as_array()
        .filter(|_| whole["status"] == "completed")
    else {
        return group.iter().map(|id| (id.clone(), whole.clone())).collect();
    };
    let refused = payload["refusedTabs"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let unavailable = payload["data"]["unavailable"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    group
        .iter()
        .map(|id| {
            let mut item = json!({});
            if let Some(tab) = tabs.iter().find(|tab| tab["tabId"] == *id) {
                item["status"] = json!("completed");
                let mut one_tab = payload.clone();
                one_tab["data"]["tabs"] = json!([tab]);
                if let Some(data) = one_tab["data"].as_object_mut() {
                    data.remove("unavailable");
                }
                if let Some(object) = one_tab.as_object_mut() {
                    object.remove("refusedTabs");
                }
                item["untrustedPageContent"] = one_tab;
                if let Some(guard) = whole.get("promptGuard") {
                    item["promptGuard"] = guard.clone();
                }
            } else if let Some((row, owned)) = refused
                .iter()
                .map(|row| (row, true))
                .chain(unavailable.iter().map(|row| (row, false)))
                .find(|(row, _)| row["tabId"] == *id)
            {
                let code = row["code"].as_str().unwrap_or_default();
                item["status"] = json!("failed");
                item["reason"] = json!(if owned {
                    reason("failed", &json!({"error":{"code":code}}))
                } else if matches!(code, "TARGET_CLOSED" | "window_closed") {
                    "TARGET_CLOSED"
                } else {
                    "UNAVAILABLE"
                });
                item["untrustedPageContent"] =
                    json!({"error":{"code":row["code"],"message":row["message"]}});
            } else {
                item["status"] = json!("failed");
                item["reason"] = json!("UNAVAILABLE");
                item["untrustedPageContent"] =
                    json!({"error":{"message":"The answer did not include this tab."}});
            }
            (id.clone(), item)
        })
        .collect()
}

/// One helper call for each group of up to 32 tabs, in every connected browser. A global failure stops further dispatch.
pub(super) async fn run(
    shared: &Arc<Shared>,
    session: &str,
    tool: &str,
    args: Value,
    consent: Option<&super::super::read_consent::Consent>,
) -> Result<Value, String> {
    let ids = args["args"]["tabIds"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut results = Vec::with_capacity(ids.len());
    let mut stopped = None;
    let mut partial = false;
    // The agent listener itself times out at 40 s. Reserve time to return all undispatched IDs.
    let cutoff = tokio::time::Instant::now() + Duration::from_secs(35);
    for group in ids.chunks(GROUP) {
        let group_rows: Vec<(Value, Value)> = if stopped.is_none() {
            let mut one = args.clone();
            one["args"]["tabIds"] = json!(group);
            let remaining = cutoff
                .saturating_duration_since(tokio::time::Instant::now())
                .min(super::super::deadline::remaining(Duration::from_secs(35)));
            match tokio::time::timeout(
                remaining,
                super::call_one_scoped(shared, session, tool, one, consent, None),
            )
            .await
            {
                Ok(Ok(answer)) => rows(&answer, group),
                Ok(Err(error)) => {
                    stopped = Some(error);
                    let item = json!({"status":"not_run","reason":"STOPPED"});
                    group.iter().map(|id| (id.clone(), item.clone())).collect()
                }
                Err(_) => {
                    stopped = Some(
                        "The inspection reached its time limit; later tabs were not inspected."
                            .to_owned(),
                    );
                    let item = json!({"status":"unknown","reason":"UNKNOWN"});
                    group.iter().map(|id| (id.clone(), item.clone())).collect()
                }
            }
        } else {
            let item = json!({"status":"not_run","reason":"STOPPED"});
            group.iter().map(|id| (id.clone(), item.clone())).collect()
        };
        for (id, item) in group_rows {
            partial |= item["status"] != "completed";
            results.push(json!({"tabId":id,"result":item}));
        }
    }
    let mut body = json!({"action":"tabs.inspect_other","status":if partial {"partial"} else {"completed"},"results":results,
        "reasonDescriptions":reason_descriptions(),
        "note":vw_browser::observe::UNTRUSTED_NOTE});
    if let Some(error) = stopped {
        if error.chars().count() > 256 {
            body["stoppedReasonTruncated"] = json!(true);
        }
        body["stoppedReason"] = json!(error.chars().take(256).collect::<String>());
    }
    let mut result = json!({"isError":false,"structuredContent":body,"content":[]});
    super::super::output::sync_text(&mut result);
    Ok(json!({"vwMcpResult":result}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_requires_valid_distinct_explicit_ids_and_plain_arguments() {
        let valid = json!({"sessionId":"s","action":"tabs.inspect_other","args":{"tabIds":[0,2_147_483_647]}});
        assert!(eligible("chrome_execute", &valid, None));
        for ids in [
            json!([]),
            json!([1]),
            json!([1, 1]),
            json!([-1, 2]),
            json!([1, 2_147_483_648_u64]),
            json!([1, "2"]),
            json!(null),
        ] {
            let mut bad = valid.clone();
            bad["args"]["tabIds"] = ids;
            assert!(!eligible("chrome_execute", &bad, None), "{bad}");
        }
        let mut extra = valid.clone();
        extra["args"]["other"] = json!(true);
        assert!(!eligible("chrome_execute", &extra, None));
        assert!(!eligible("chrome_execute", &valid, Some("preflight")));
    }

    #[test]
    fn output_budget_keeps_all_tab_ids_and_reasons() {
        let rows: Vec<_> = (0..100)
            .map(|id| {
                json!({"tabId":2_147_483_647_u64-id,"result":{
            "status":"failed","reason":"TARGET_CLOSED",
            "untrustedPageContent":{"error":{"message":"x".repeat(2000)}}}})
            })
            .collect();
        let mut result = json!({"structuredContent":{"action":"tabs.inspect_other","status":"partial","results":rows,
            "reasonDescriptions":{"TARGET_CLOSED":"The tab was closed.","UNAVAILABLE":"The tab is unavailable or outside this chat; inspect its details for the browser's reason.","DISCONNECTED":"The browser connection is unavailable.","PAUSED":"Browser control is paused.","UNKNOWN":"The inspection outcome is unknown.","STOPPED":"The inspection stopped before this tab was inspected."},
            "note":vw_browser::observe::UNTRUSTED_NOTE},"content":[]});
        super::super::super::output::guard(&mut result);
        let body = &result["structuredContent"];
        assert!(super::super::super::output::fits(
            body,
            super::super::super::output::READ_LIMIT
        ));
        assert_eq!(body["results"].as_array().unwrap().len(), 100);
        for (id, row) in body["results"].as_array().unwrap().iter().enumerate() {
            assert_eq!(
                row["tabId"],
                2_147_483_647_u64 - u64::try_from(id).unwrap_or_default()
            );
            let reason = row.get("reason").unwrap_or(&row["result"]["reason"]);
            assert_eq!(reason, "TARGET_CLOSED");
        }
        assert!(body["outputLimit"].is_string());
    }

    #[test]
    fn the_new_kinds_survive_the_output_limit_with_their_words() {
        let rows: Vec<_> = (0..100)
            .map(|id| {
                let kind = if id % 2 == 0 { "BUSY" } else { "NOT_RUNNING" };
                json!({"tabId":id,"result":{"status":"failed","reason":kind,
                    "untrustedPageContent":{"error":{"message":"x".repeat(2000)}}}})
            })
            .collect();
        let mut result = json!({"structuredContent":{"action":"tabs.inspect_other","status":"partial","results":rows,
            "reasonDescriptions":reason_descriptions(),
            "note":vw_browser::observe::UNTRUSTED_NOTE},"content":[]});
        super::super::super::output::guard(&mut result);
        let body = &result["structuredContent"];
        assert!(body["outputLimit"].is_string(), "the details were dropped");
        for (id, row) in body["results"].as_array().unwrap().iter().enumerate() {
            let reason = row.get("reason").unwrap_or(&row["result"]["reason"]);
            assert_eq!(reason, if id % 2 == 0 { "BUSY" } else { "NOT_RUNNING" });
        }
        assert!(body["reasonDescriptions"]["BUSY"].is_string());
        assert!(body["reasonDescriptions"]["NOT_RUNNING"].is_string());
    }
}
