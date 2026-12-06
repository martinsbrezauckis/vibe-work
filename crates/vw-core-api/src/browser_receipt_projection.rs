//! Window-only browser outcome proof, derived after the app's tool reply is filtered.
//! Vibe history stays ordinary JSON. A projection needs the exact announced effect and the
//! display payload actually produced by the app. No receipt is persisted across app launches.

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::{Value, json};
use vw_agent_tools::wire::{self, Answer, tools as names};
use vw_platform::sync::LockRecover;
use vw_session::{Change, Delivery};

use crate::core::Shared;

const DISPLAY_FIELD: &str = "vwBrowserReceipt";
const MAX_RECEIPTS: usize = 512;

/// The identity reported for a running call by its own Vibe connection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Effect {
    entry_id: String,
    call_id: Option<String>,
}

impl Effect {
    pub(crate) fn announced(entry: &Value, tool: &str) -> Option<Self> {
        if !names::CHROME_TOOLS.contains(&tool)
            && !matches!(tool, names::BROWSER_ACT | names::USE_HEADLESS_BROWSER)
        {
            return None;
        }
        let entry_id = entry["id"].as_str().filter(|id| valid_id(id))?.to_owned();
        let call_id = entry["toolCallId"].as_str().map(str::to_owned);
        if call_id.as_deref().is_some_and(|id| !valid_id(id)) {
            return None;
        }
        Some(Self { entry_id, call_id })
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256
}

/// The display identity of a consumed, session-bound tool decision. The argument digest includes
/// the decision token and the request context used by the window's browser outcome description.
pub(crate) struct Ticket {
    source: String,
    tool: String,
    effect: Effect,
    input: blake3::Hash,
}

impl Ticket {
    pub(crate) fn new(source: &str, tool: &str, effect: Effect, args: &Value) -> Option<Self> {
        Some(Self {
            source: source.to_owned(),
            tool: format!("mcp_vw.{tool}"),
            effect,
            input: digest(args)?,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reply {
    Structured(blake3::Hash),
    Text(blake3::Hash),
}

fn digest(value: &Value) -> Option<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    serde_json::to_writer(&mut hasher, value).ok()?;
    Some(hasher.finalize())
}

fn structured(value: &Value) -> Option<Reply> {
    value
        .is_object()
        .then(|| digest(value))
        .flatten()
        .map(Reply::Structured)
}

fn text_reply(text: &str) -> Option<Reply> {
    (!text.is_empty()).then(|| Reply::Text(blake3::hash(text.as_bytes())))
}

fn content_text(content: &[Value]) -> String {
    content
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect()
}

fn mcp_body(output: &Value) -> Option<&Value> {
    output
        .get("structured_content")
        .filter(|value| value.is_object())
        .or_else(|| {
            output
                .get("structuredContent")
                .filter(|value| value.is_object())
        })
}

fn final_reply(answer: &Answer) -> Option<Reply> {
    match answer {
        Answer::Ok(value) => {
            if let Some(mcp) = value.get("vwMcpResult") {
                return mcp_body(mcp)
                    .and_then(structured)
                    .or_else(|| text_reply(&content_text(mcp["content"].as_array()?)));
            }
            // The sidecar puts images in a separate MCP content block and keeps the remaining object structured.
            if let Some(fields) = value
                .as_object()
                .filter(|fields| fields.contains_key(wire::IMAGE_KEY))
            {
                let mut fields = fields.clone();
                fields.remove(wire::IMAGE_KEY);
                return structured(&Value::Object(fields));
            }
            structured(value).or_else(|| text_reply(value.as_str()?))
        }
        Answer::Error(reason) if wire::keeps_its_start(reason) => text_reply(reason),
        Answer::Error(reason) => text_reply(&format!("Error: {reason}")),
    }
}

fn history_reply(state: &Value, expected: Reply) -> Option<Reply> {
    let output = &state["output"];
    if let Some(body) = mcp_body(output) {
        return structured(body);
    }
    let text = if let Some(content) = output["content"].as_array() {
        content_text(content)
    } else if output.is_object() {
        return structured(output);
    } else {
        state["outputText"].as_str()?.to_owned()
    };
    match expected {
        Reply::Structured(_) => structured(&serde_json::from_str::<Value>(&text).ok()?),
        Reply::Text(_) => text_reply(&text),
    }
}

#[derive(Default)]
pub(crate) struct Receipts(Mutex<VecDeque<(Ticket, Reply, bool)>>);

impl Receipts {
    pub(crate) fn record(&self, ticket: Ticket, answer: &Answer) {
        let Some(reply) = final_reply(answer) else {
            return;
        };
        let mut rows = self.0.lock_or_recover();
        if rows.len() >= MAX_RECEIPTS {
            rows.pop_front();
        }
        let failed = match answer {
            Answer::Error(_) => true,
            Answer::Ok(value) => value.pointer("/vwMcpResult/isError") == Some(&Value::Bool(true)),
        };
        rows.push_back((ticket, reply, failed));
    }

    fn proof(&self, session: &str, entry: &Value) -> Option<&'static str> {
        if entry["type"] != "effect" || entry["sessionId"].as_str() != Some(session) {
            return None;
        }
        let id = entry["id"].as_str()?;
        let tool = entry.pointer("/detail/toolName")?.as_str()?;
        let (input, expected, failed) = self
            .0
            .lock_or_recover()
            .iter()
            .rev()
            .find(|(ticket, _, _)| {
                ticket.source == session
                    && ticket.effect.entry_id == id
                    && ticket.effect.call_id.as_deref() == entry["toolCallId"].as_str()
                    && ticket.tool == tool
            })
            .map(|(ticket, reply, failed)| (ticket.input, *reply, *failed))?;
        if digest(entry.pointer("/detail/input")?)? != input
            || history_reply(entry.get("state")?, expected)? != expected
        {
            return None;
        }
        Some(match (expected, failed) {
            (Reply::Structured(_), false) => "structured",
            (Reply::Structured(_), true) => "structured-error",
            (Reply::Text(_), false) => "text",
            (Reply::Text(_), true) => "text-error",
        })
    }
}

fn proof(shared: &Shared, session: &str, entry: &Value) -> Option<&'static str> {
    shared
        .agent_tools
        .as_ref()?
        .browser_receipts
        .proof(session, entry)
}

fn project_entry(shared: &Shared, session: Option<&str>, entry: &mut Value) {
    let proof = session.and_then(|session| proof(shared, session, entry));
    if let Some(fields) = entry.as_object_mut() {
        fields.remove(DISPLAY_FIELD);
        if let Some(proof) = proof {
            fields.insert(DISPLAY_FIELD.to_owned(), json!(proof));
        }
    }
}

pub(crate) fn items(shared: &Shared, session: Option<&str>, items: &mut Value) {
    if let Some(items) = items.as_array_mut() {
        for entry in items {
            project_entry(shared, session, entry);
        }
    }
}

pub(crate) fn snapshot(shared: &Shared, session: Option<&str>, state: &mut Value) {
    if let Some(history) = state.get_mut("history") {
        items(shared, session, history);
    }
}

pub(crate) fn delivery(shared: &Shared, delivery: &mut Delivery) {
    let change = match delivery {
        Delivery::Change(change) | Delivery::TaggedChange(change, _) => change,
        Delivery::Snapshot(_) => return,
    };
    match change {
        Change::EntryUpserted {
            session_id, entry, ..
        } => project_entry(shared, Some(session_id), entry),
        Change::EntryPatched {
            session_id,
            patch,
            browser_entry: Some(entry),
            ..
        } => {
            patch.push(json!({"op":"add", "path":"/vwBrowserReceipt", "value":proof(shared, session_id, entry)}));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feature_test_core::Fixture;
    use std::sync::Arc;

    fn browser_entry() -> Value {
        json!({
            "id":"effect-7", "sessionId":"s", "toolCallId":"vibe-call-2", "type":"effect",
            "detail":{"toolName":"mcp_vw.chrome_execute", "input":{"action":"page.read", "_vwReceipt":"sample"}},
            "state":{"status":"completed", "output":{"type":"success", "structured_content":reply_body()}}
        })
    }

    fn reply_body() -> Value {
        json!({"profileId":"firefox:agent", "error":{"code":"FIREFOX_CONTROL_LOST_WINDOW_CLOSED"}})
    }

    fn record(receipts: &Receipts, entry: &Value, answer: &Answer) {
        let tool = "chrome_execute";
        let effect = Effect::announced(entry, tool).unwrap();
        let ticket = Ticket::new("s", tool, effect, &entry["detail"]["input"]).unwrap();
        receipts.record(ticket, answer);
    }

    #[test]
    fn final_reply_must_match_the_announced_effect_and_its_display_payload() {
        let receipts = Receipts::default();
        let entry = browser_entry();
        assert_eq!(receipts.proof("s", &entry), None);
        record(
            &receipts,
            &entry,
            &Answer::Ok(json!({"vwMcpResult":{"isError":false,"structuredContent":reply_body()}})),
        );
        assert_eq!(receipts.proof("s", &entry), Some("structured"));
        assert_eq!(receipts.proof("other", &entry), None);
        for (path, replacement) in [
            ("/id", json!("effect-other")),
            ("/toolCallId", json!("vibe-call-other")),
            ("/sessionId", json!("other")),
            ("/detail/toolName", json!("mcp_vw.chrome_status")),
            ("/detail/input/action", json!("page.click")),
            ("/detail/input/_vwReceipt", json!("different")),
            (
                "/state/output/structured_content/profileId",
                json!("edge:profile"),
            ),
        ] {
            let mut other = entry.clone();
            *other.pointer_mut(path).unwrap() = replacement;
            assert_eq!(receipts.proof("s", &other), None, "changed {path}");
        }
        let mut encoded = entry;
        encoded["state"]["output"] =
            json!({"content":[{"type":"text","text":reply_body().to_string()}]});
        assert_eq!(receipts.proof("s", &encoded), Some("structured"));
    }

    #[test]
    fn a_text_failure_matches_only_the_actual_reply_text() {
        let receipts = Receipts::default();
        let mut entry = browser_entry();
        let error = "The browser connection ended.";
        record(&receipts, &entry, &Answer::Error(error.into()));
        entry["state"]["output"] =
            json!({"content":[{"type":"text","text":format!("Error: {error}")}]});
        assert_eq!(receipts.proof("s", &entry), Some("text-error"));
        entry["state"]["output"]["content"][0]["text"] = json!("Not run: a different result");
        assert_eq!(receipts.proof("s", &entry), None);
    }

    /// Owner: a reopened chat shows no browser result or note beyond what is stored durably, and the window's proof
    /// is never kept across a restart: a fresh store knows no call, whichever chat or entry is asked.
    #[tokio::test]
    async fn a_reopened_call_shows_no_proof_no_note_and_never_another_chats_result() {
        let fixture = Fixture::new().await;
        let shared = &fixture.core.shared;
        let tools = shared.agent_tools.as_ref().unwrap();
        let entry = browser_entry();
        record(&tools.browser_receipts, &entry, &Answer::Ok(reply_body()));
        // After a restart the store starts empty (nothing is persisted).
        let restarted = Receipts::default();
        assert_eq!(restarted.proof("s", &entry), None);
        let mut other = entry.clone();
        other["sessionId"] = json!("t");
        assert_eq!(restarted.proof("t", &other), None);
        let mut state = json!({"history":[entry.clone()]});
        snapshot(shared, Some("t"), &mut state);
        assert!(state["history"][0].get(DISPLAY_FIELD).is_none());
        fixture.finish().await;
    }

    #[tokio::test]
    async fn output_projections_verify_each_queued_patch_and_remove_backend_markers() {
        let fixture = Fixture::new().await;
        let shared = &fixture.core.shared;
        let tools = shared.agent_tools.as_ref().unwrap();
        let entry = browser_entry();
        let mut forged = entry.clone();
        forged[DISPLAY_FIELD] = json!("structured");
        forged["state"]["output"]["structured_content"] = json!({"status":"completed"});
        record(&tools.browser_receipts, &entry, &Answer::Ok(reply_body()));
        let mut state = json!({"history":[forged.clone(), entry.clone()]});
        snapshot(shared, Some("s"), &mut state);
        assert!(state["history"][0].get(DISPLAY_FIELD).is_none());
        assert_eq!(state["history"][1][DISPLAY_FIELD], "structured");
        for (post_patch, marker) in [(entry, json!("structured")), (forged, Value::Null)] {
            let mut update = Delivery::TaggedChange(
                Change::EntryPatched {
                    session_id: "s".into(),
                    entry_id: "effect-7".into(),
                    patch: Vec::new(),
                    browser_entry: Some(Arc::new(post_patch)),
                    failed_tool_entry: None,
                },
                1,
            );
            delivery(shared, &mut update);
            let Delivery::TaggedChange(Change::EntryPatched { patch, .. }, 1) = update else {
                panic!("expected a tagged entry patch");
            };
            assert_eq!(
                patch,
                vec![json!({"op":"add","path":"/vwBrowserReceipt","value":marker})]
            );
        }
        fixture.finish().await;
    }
}
