//! Browser turn accounting around forwarded start, retry, and failed send commands.
//! Called by the dispatcher; store evidence prevents a replayed retry from reopening browser work.
use crate::core::Core;
use serde_json::Value;

impl Core {
    /// Tracks browser use for a submitted or queued turn before forwarding it.
    pub(crate) fn start_browser_turn(&self, method: &str, params: &Value) -> Option<String> {
        // The user's next message lifts a Stop of the agent's browser use.
        let browser_start = matches!(method, "turn/start" | "turn/retry" | "session/turn/enqueue")
            .then(|| {
                params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .flatten();
        if let Some(id) = &browser_start {
            // A repeated native key can return an older receipt. It must not reserve browser
            // work again, clear question holds, or resume a browser the person stopped.
            if method == "turn/retry" && self.retry_has_moved(id, params) {
                return None;
            }
            crate::stops::begin_browser_turn(&self.shared, id);
        }
        browser_start
    }

    /// Positive store evidence that this retry cannot start a new browser turn.
    pub(super) fn retry_has_moved(&self, id: &str, params: &Value) -> bool {
        self.shared.store.view(id).is_some_and(|view| {
            view.state["turns"]
                .as_array()
                .and_then(|turns| turns.last())
                .is_some_and(|turn| {
                    let Some(latest) = turn["id"].as_str().filter(|id| !id.is_empty()) else {
                        return false;
                    };
                    params["expectedTurnId"]
                        .as_str()
                        .filter(|expected| !expected.is_empty())
                        .is_some_and(|expected| latest != expected)
                        || matches!(
                            turn["status"].as_str(),
                            Some("in_progress" | "completed" | "cancelled")
                        )
                })
        })
    }

    /// Release browser use after a failed send when no turn is active.
    pub(super) async fn release_failed_browser_turn(&self, id: &str) {
        if let Some(hub) = &self.shared.preview {
            hub.service.browser_turn_observed(id);
            let active = self.shared.store.view(id).is_some_and(|view| {
                view.state["turns"]
                    .as_array()
                    .is_some_and(|turns| turns.iter().any(|turn| turn["status"] == "in_progress"))
            });
            if !active && let Some(epoch) = hub.service.browser_turn_epoch(id) {
                crate::browser::turn_ended(&self.shared, id, epoch).await;
            }
        }
    }
}
