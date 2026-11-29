//! Local model reply fixture for approval-card behavior in current and retained policy tests.
use serde_json::{Value, json};

pub(super) fn delta(last: Option<&Value>) -> (Value, bool) {
    // Accept edits auto-approves file writes; shell commands with a write still open a card.
    let text = last
        .filter(|message| message["role"] == "user")
        .map(Value::to_string)
        .unwrap_or_default();
    let approval =
        text.contains("defaultpin-shell-approval") || text.contains("defaultpin-approval");
    let delta = if approval {
        json!({"role":"assistant","content":"","tool_calls":[{"id":"call_dp1","type":"function","index":0,
            "function":{"name":"bash","arguments":"{\"command\":\"printf x > dp.txt\"}"}}]})
    } else {
        json!({"role":"assistant","content":"OK"})
    };
    (delta, approval)
}
