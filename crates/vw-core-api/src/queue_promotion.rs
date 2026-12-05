//! Keeps acknowledged queue work attached while Vibe promotes it into a turn.
//! Called by forwarded queue mutations, the queue-return pump and quiet-chat checks.
use std::collections::HashMap;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;
use vw_gate::Reply;
use vw_platform::sync::LockRecover;

use super::Returns;
use crate::channels::{ChannelKey, Channels};
use crate::core::Shared;
use crate::error::{CoreError, ErrorCode};

// The pinned Vibe package admits this many native queue items, including an in-flight promotion.
const NATIVE_QUEUE_LIMIT: usize = 32;
const MAX_QUEUE_ID_BYTES: usize = 128;
// The gate allows a 128-character user-entry anchor with up to four bytes per character.
const MAX_ANCHOR_BYTES: usize = 512;
const NOTICE_AFTER: Duration = Duration::from_secs(30);

pub(super) struct AcceptedQueue {
    key: ChannelKey,
    items: HashMap<String, PendingItem>,
    uncertain: bool,
    notice: Option<(Instant, bool)>,
}

struct PendingItem {
    user_entry: Option<String>,
    context_promotion: ContextPromotion,
}

enum ContextPromotion {
    AwaitingPresence,
    Visible,
    Promoting(TurnBoundary),
}

/// The native context bridge drops the item and entry IDs and starts no turn.
/// Its later-turn fallback begins at the visible promotion gap, after preceding turns.
enum TurnBoundary {
    BeforeFirst,
    After(String),
}

impl TurnBoundary {
    fn at_promotion(state: &Value, turns: &[Value]) -> Option<Self> {
        let id = bounded_id(&state["session"]["status"]["activeTurnId"])
            .or_else(|| turns.last().and_then(|turn| bounded_id(&turn["id"])));
        match id {
            Some(id) => Some(Self::After(id.to_owned())),
            None if turns.is_empty() => Some(Self::BeforeFirst),
            None => None,
        }
    }

    fn later_completed(&self, turns: &[Value]) -> bool {
        let later = match self {
            Self::BeforeFirst => turns,
            Self::After(id) => {
                let Some(index) = turns.iter().rposition(|turn| turn["id"] == id.as_str()) else {
                    return false;
                };
                &turns[index + 1..]
            }
        };
        later.iter().any(|turn| turn["status"] == "completed")
    }
}

fn bounded_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty() && id.len() <= MAX_QUEUE_ID_BYTES && !id.chars().any(char::is_control)
    })
}

fn writes_item(method: &str) -> bool {
    matches!(
        method,
        "session/turn/enqueue" | "session/turn/queue/replace" | "session/turn/queue/edit/save"
    )
}

fn terminal(turn: &Value) -> bool {
    matches!(
        turn["status"].as_str(),
        Some("completed" | "failed" | "interrupted")
    )
}

fn exact_turn(item: &str, user_entry: Option<&str>, turn: &Value) -> bool {
    if !terminal(turn) {
        return false;
    }
    let native_item = turn["queueItemId"].as_str();
    let native_entry = turn["inputEntryId"].as_str();
    match (native_item, native_entry, user_entry) {
        (Some(native_item), Some(native_entry), Some(user_entry)) => {
            native_item == item && native_entry == user_entry
        }
        _ => {
            native_item == Some(item) || user_entry.is_some_and(|entry| native_entry == Some(entry))
        }
    }
}

impl AcceptedQueue {
    fn new(key: ChannelKey) -> Self {
        Self {
            key,
            items: HashMap::new(),
            uncertain: false,
            notice: None,
        }
    }

    fn full(&self) -> bool {
        self.items.len() + usize::from(self.uncertain) >= NATIVE_QUEUE_LIMIT
    }

    fn record(&mut self, method: &str, params: &Value, reply: &Reply) {
        let item = bounded_id(&reply.result["queueItemId"]);
        let valid = reply
            .generation
            .is_none_or(|generation| generation == self.key.0)
            && (method == "session/turn/enqueue" || item == bounded_id(&params["queueItemId"]));
        let user_entry = match reply.user_entry_ids.as_slice() {
            [] if params["entries"].as_array().is_some_and(|entries| {
                !entries.is_empty() && entries.iter().all(|entry| entry["role"] == "context")
            }) =>
            {
                None
            }
            [entry] if !entry.is_empty() && entry.len() <= MAX_ANCHOR_BYTES => Some(entry.clone()),
            _ => {
                self.uncertain = true;
                return;
            }
        };
        let Some(item) = item.filter(|id| valid && (!self.full() || self.items.contains_key(*id)))
        else {
            self.uncertain = true;
            return;
        };
        if method == "session/turn/enqueue"
            && let Some(previous) = self.items.get(item)
        {
            self.uncertain |= previous.user_entry != user_entry;
            return;
        }
        self.items.insert(
            item.to_owned(),
            PendingItem {
                user_entry,
                context_promotion: ContextPromotion::AwaitingPresence,
            },
        );
    }

    fn reconcile(&mut self, state: &Value) -> bool {
        let turns = state["turns"].as_array().map(Vec::as_slice);
        let visible = state["turnQueue"]["items"].as_array();
        let paused = state["turnQueue"]["paused"] == true;
        self.items.retain(|id, pending| {
            let Some(turns) = turns else { return true };
            if turns
                .iter()
                .any(|turn| exact_turn(id, pending.user_entry.as_deref(), turn))
            {
                return false;
            }
            // Prompt receipts need the exact terminal item. Context-only work has no such receipt.
            if pending.user_entry.is_some() {
                return true;
            }
            let Some(visible) = visible else { return true };
            if visible.iter().any(|row| row["id"] == id.as_str()) {
                pending.context_promotion = ContextPromotion::Visible;
                return true;
            }
            match &pending.context_promotion {
                // The enqueue response can precede Vibe's first queue snapshot. An earlier empty
                // view cannot prove that the acknowledged item has already left the queue.
                ContextPromotion::AwaitingPresence => true,
                ContextPromotion::Visible => {
                    if let Some(boundary) = TurnBoundary::at_promotion(state, turns) {
                        pending.context_promotion = ContextPromotion::Promoting(boundary);
                    }
                    true
                }
                ContextPromotion::Promoting(boundary) => !boundary.later_completed(turns),
            }
        });
        if self.items.is_empty() && !self.uncertain {
            self.notice = None;
        }
        self.uncertain
            || self.items.keys().any(|item| {
                !paused
                    || visible.is_none_or(|rows| !rows.iter().any(|row| row["id"] == item.as_str()))
            })
    }
}

impl Returns {
    pub(crate) fn admit_prompt_write(
        &self,
        id: &str,
        key: ChannelKey,
        method: &str,
        params: &Value,
    ) -> Result<(), CoreError> {
        if !writes_item(method) {
            return Ok(());
        }
        let state = self.0.lock_or_recover();
        let full = state.accepted_prompts.get(id).is_some_and(|queue| {
            queue.key == key
                && queue.full()
                && (method == "session/turn/enqueue"
                    || bounded_id(&params["queueItemId"])
                        .is_none_or(|item| !queue.items.contains_key(item)))
        });
        if !full {
            return Ok(());
        }
        let mut error = CoreError::new(
            ErrorCode::Denied,
            format!("Turn queue is full ({NATIVE_QUEUE_LIMIT} items)"),
        )
        .with_method(method);
        error.server_code = Some("conflict".to_owned());
        Err(error)
    }

    pub(crate) fn record_prompt_reply(
        &self,
        id: &str,
        key: ChannelKey,
        method: &str,
        params: &Value,
        reply: &Reply,
        paused_removal: bool,
    ) {
        if writes_item(method) {
            let mut state = self.0.lock_or_recover();
            let queue = state
                .accepted_prompts
                .entry(id.to_owned())
                .or_insert_with(|| AcceptedQueue::new(key));
            if queue.key == key {
                queue.record(method, params, reply);
            }
        } else if let Some(item) = bounded_id(&params["queueItemId"])
            && ((method == "session/turn/queue/steer"
                && reply.result["queueItemId"] == item
                && reply.result["turnId"].as_str() == params["expectedTurnId"].as_str())
                || (method == "session/turn/queue/remove" && paused_removal))
        {
            self.settle_prompt(id, key, item);
        }
    }

    pub(super) fn settle_prompt(&self, id: &str, key: ChannelKey, item: &str) {
        if let Some(queue) = self.0.lock_or_recover().accepted_prompts.get_mut(id)
            && queue.key == key
        {
            queue.items.remove(item);
        }
    }

    pub(crate) fn retire_prompt_channel(&self, id: &str, key: ChannelKey) {
        let mut state = self.0.lock_or_recover();
        if state
            .accepted_prompts
            .get(id)
            .is_some_and(|queue| queue.key == key)
        {
            state.accepted_prompts.remove(id);
        }
    }

    pub(crate) fn retire_disconnected_prompts(&self, channels: &Channels) {
        let bound: Vec<_> = self
            .0
            .lock_or_recover()
            .accepted_prompts
            .iter()
            .map(|(id, queue)| (id.clone(), queue.key))
            .collect();
        for (id, key) in bound {
            if channels.key_of(&id) != Some(key) {
                self.retire_prompt_channel(&id, key);
            }
        }
    }

    pub(crate) fn had_queued_prompts(&self, id: &str, key: ChannelKey) -> bool {
        self.0
            .lock_or_recover()
            .accepted_prompts
            .get(id)
            .is_some_and(|queue| queue.key == key)
    }

    pub(crate) fn promotion_pending(&self, id: &str, key: ChannelKey, state: &Value) -> bool {
        self.0
            .lock_or_recover()
            .accepted_prompts
            .get_mut(id)
            .is_some_and(|queue| queue.key == key && queue.reconcile(state))
    }

    pub(crate) fn start_prompt_deferral(&self, id: &str, key: ChannelKey) -> Option<Instant> {
        let mut state = self.0.lock_or_recover();
        let queue = state
            .accepted_prompts
            .get_mut(id)
            .filter(|queue| queue.key == key)?;
        if queue.notice.is_some() {
            return None;
        }
        let deadline = Instant::now() + NOTICE_AFTER;
        queue.notice = Some((deadline, false));
        Some(deadline)
    }

    pub(crate) fn warn_after_deferral(&self, id: &str, key: ChannelKey) -> bool {
        let mut state = self.0.lock_or_recover();
        let Some((deadline, warned)) = state
            .accepted_prompts
            .get_mut(id)
            .filter(|queue| queue.key == key)
            .and_then(|queue| queue.notice.as_mut())
        else {
            return false;
        };
        if *warned || Instant::now() < *deadline {
            return false;
        }
        *warned = true;
        true
    }
}

/// A Remove reply carries no distinction between removing a waiting item and finding it
/// already promoted. Only a read of the exact item on the paused channel proves removal is safe.
pub(crate) async fn paused_removal(
    shared: &Shared,
    method: &str,
    params: &Value,
) -> Option<ChannelKey> {
    let id = params["sessionId"]
        .as_str()
        .filter(|_| method == "session/turn/queue/remove")?;
    let item = params["queueItemId"].as_str()?;
    if !shared
        .store
        .view(id)
        .is_some_and(|view| view.state["turnQueue"]["paused"] == true)
    {
        return None;
    }
    let key = shared.channels.key_of(id)?;
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        shared
            .gate
            .call("session/turn/queue/read", json!({"sessionId":id}), None),
    )
    .await
    .ok()?
    .ok()?;
    let queue = &result.result["queue"];
    (shared.channels.key_of(id) == Some(key)
        && queue["paused"] == true
        && queue["items"]
            .as_array()?
            .iter()
            .any(|row| row["id"] == item))
    .then_some(key)
}

#[cfg(test)]
mod tests {
    use super::{AcceptedQueue, MAX_QUEUE_ID_BYTES, NATIVE_QUEUE_LIMIT, Reply, Returns, json};

    #[test]
    fn invalid_acknowledgements_use_one_uncertain_slot() {
        let mut queue = AcceptedQueue::new((1, 5));
        let params = json!({"queueItemId":"current-item"});
        let reply = |item: String| Reply {
            result: json!({"queueItemId":item}),
            client_user_message_id: None,
            user_entry_ids: vec!["user-entry".to_owned()],
            generation: Some(1),
        };
        for length in (MAX_QUEUE_ID_BYTES + 1)..(MAX_QUEUE_ID_BYTES + 65) {
            queue.record("session/turn/enqueue", &params, &reply("a".repeat(length)));
        }
        queue.record(
            "session/turn/queue/replace",
            &params,
            &reply("unrelated-item".to_owned()),
        );
        assert_eq!(queue.items.len(), 0);
        assert!(queue.uncertain);
        assert!(queue.reconcile(&json!({"turnQueue":{"items":[],"paused":false},"turns":[]})));
    }

    #[test]
    fn enqueue_capacity_does_not_accept_an_extra_queue_id() {
        let returns = Returns::default();
        let key = (1, 5);
        for number in 0..NATIVE_QUEUE_LIMIT {
            let reply = Reply {
                result: json!({"queueItemId":format!("accepted-{number}")}),
                client_user_message_id: None,
                user_entry_ids: vec![format!("entry-{number}")],
                generation: Some(1),
            };
            returns.record_prompt_reply(
                "chat",
                key,
                "session/turn/enqueue",
                &json!({}),
                &reply,
                false,
            );
        }
        let error = returns
            .admit_prompt_write(
                "chat",
                key,
                "session/turn/enqueue",
                &json!({"queueItemId":"accepted-0"}),
            )
            .unwrap_err();
        assert_eq!(error.server_code.as_deref(), Some("conflict"));
    }

    #[test]
    fn a_conflicting_duplicate_acknowledgement_keeps_the_earlier_anchor() {
        let mut queue = AcceptedQueue::new((1, 5));
        let reply = |entry: &str| Reply {
            result: json!({"queueItemId":"same-item"}),
            client_user_message_id: None,
            user_entry_ids: vec![entry.to_owned()],
            generation: Some(1),
        };
        queue.record("session/turn/enqueue", &json!({}), &reply("original-entry"));
        queue.record(
            "session/turn/enqueue",
            &json!({}),
            &reply("unrelated-entry"),
        );
        assert_eq!(
            queue.items["same-item"].user_entry.as_deref(),
            Some("original-entry")
        );
        assert!(queue.uncertain);
    }

    #[test]
    fn a_conflicting_terminal_entry_cannot_settle_the_queue_id() {
        let mut queue = AcceptedQueue::new((1, 5));
        let reply = Reply {
            result: json!({"queueItemId":"same-item"}),
            client_user_message_id: None,
            user_entry_ids: vec!["original-entry".to_owned()],
            generation: Some(1),
        };
        queue.record("session/turn/enqueue", &json!({}), &reply);
        let state = json!({"turnQueue":{"items":[],"paused":false},"turns":[
            {"status":"completed","queueItemId":"same-item","inputEntryId":"unrelated-entry"}
        ]});
        assert!(
            queue.reconcile(&state),
            "the two native IDs must agree before the item is settled"
        );
    }

    #[test]
    fn context_only_needs_a_visible_item_before_an_empty_snapshot_can_be_promotion() {
        let mut queue = AcceptedQueue::new((1, 5));
        let params = json!({"entries":[{"role":"context"}]});
        let reply = Reply {
            result: json!({"queueItemId":"context-item"}),
            client_user_message_id: None,
            user_entry_ids: Vec::new(),
            generation: Some(1),
        };
        queue.record("session/turn/enqueue", &params, &reply);

        let mut state = json!({"turns":[], "turnQueue":{"items":[],"paused":false}});
        assert!(queue.reconcile(&state));
        state["turns"] = json!([{"id":"prior","status":"completed"}]);
        assert!(
            queue.reconcile(&state),
            "pre-publication empty cannot establish promotion"
        );

        state["turnQueue"]["items"] = json!([{"id":"context-item"}]);
        assert!(queue.reconcile(&state));
        state["turnQueue"]["items"] = json!([]);
        assert!(queue.reconcile(&state));
        state["turns"] = json!([
            {"id":"prior","status":"completed"},
            {"id":"after-promotion","status":"completed"}
        ]);
        assert!(!queue.reconcile(&state));
    }
}
