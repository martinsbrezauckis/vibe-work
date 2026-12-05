//! Queue promotion, channel retirement and warning checks at the Core boundary.
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::{Why, not_free};
use crate::Origin;

fn bind_queue_peer(
    core: &crate::Core,
    key: crate::channels::ChannelKey,
    distinct_ids: bool,
) -> tokio::task::JoinHandle<()> {
    let (client, server) = tokio::io::duplex(16_384);
    let (read, write) = tokio::io::split(client);
    let connection =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer("chat", connection, key);
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let request: Value = serde_json::from_str(&line).unwrap();
            let result = if request["method"] == "session/turn/enqueue" {
                let item = if distinct_ids {
                    format!("accepted-{}", request["id"])
                } else {
                    "accepted-queue-item".to_owned()
                };
                json!({"queueItemId":item,"waits":true})
            } else {
                json!({})
            };
            let response = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
            write
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        }
    })
}

#[tokio::test]
async fn an_accepted_prompt_holds_a_chat_until_the_promoted_turn_is_observed() {
    let core = crate::offline_core::start("instruction-queue-promotion").await;
    let peer = bind_queue_peer(&core, (0, 1), false);
    let mut state = json!({
        "session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},
        "turns":[{"id":"earlier","status":"completed"}],
        "turnQueue":{"items":[],"paused":false},
        "history":[],
        "eventId":1,
    });
    drop(
        core.shared
            .store
            .load(state.clone(), vw_session::LoadKind::New)
            .unwrap(),
    );
    let reply = core.forward(
        Origin::Ui,
        "session/turn/enqueue",
        json!({"sessionId":"chat","entries":[{"role":"user","content":[{"type":"text","text":"queued work"}]}]}),
        None,
    ).await.unwrap();
    assert_eq!(reply.result["queueItemId"], "accepted-queue-item");
    assert_eq!(reply.user_entry_ids.len(), 1);
    let before_start = not_free(&core.shared, "chat");
    state["turns"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"promoted","status":"completed","queueItemId":"accepted-queue-item"}));
    state["eventId"] = json!(2);
    drop(
        core.shared
            .store
            .load(state, vw_session::LoadKind::Replace)
            .unwrap(),
    );
    let after_completion = not_free(&core.shared, "chat");
    core.shutdown().await;
    peer.abort();
    let _ = peer.await;
    assert_eq!(
        before_start,
        Some(Why::Working),
        "visible empty queue is not proof of settled work"
    );
    assert_eq!(
        after_completion, None,
        "a completed queued turn permits the idle refresh"
    );
}

#[tokio::test]
async fn an_acknowledged_context_only_item_waits_for_a_later_completed_turn() {
    let core = crate::offline_core::start("instruction-context-promotion").await;
    let peer = bind_queue_peer(&core, (0, 1), false);
    let mut state = json!({
        "session":{"id":"chat","cwd":core.shared.default_cwd,
            "status":{"type":"running","activeTurnId":"earlier"}},
        "turns":[{"id":"earlier","status":"in_progress"}],
        "turnQueue":{"items":[],"paused":false},
        "history":[],
        "eventId":1,
    });
    let snapshot = |state: &Value, kind| {
        drop(core.shared.store.load(state.clone(), kind).unwrap());
        not_free(&core.shared, "chat")
    };
    snapshot(&state, vw_session::LoadKind::New);
    let reply = core.forward(
        Origin::Ui,
        "session/turn/enqueue",
        json!({"sessionId":"chat","entries":[{"role":"context","content":[{"type":"text","text":"queued context"}]}]}),
        None,
    ).await.unwrap();
    assert_eq!(reply.result["queueItemId"], "accepted-queue-item");
    assert_eq!(reply.user_entry_ids, Vec::<String>::new());

    // The native queue can still complete an earlier item before the context reaches its head.
    state["turns"][0]["status"] = json!("completed");
    state["turns"].as_array_mut().unwrap().push(
        json!({"id":"predecessor","status":"in_progress","queueItemId":"earlier-queue-item"}),
    );
    state["session"]["status"] = json!({"type":"running","activeTurnId":"predecessor"});
    state["turnQueue"]["items"] = json!([{"id":"accepted-queue-item"}]);
    state["eventId"] = json!(2);
    snapshot(&state, vw_session::LoadKind::Replace);
    crate::queue_return::observe(
        &core.shared,
        &vw_session::Change::QueueReplaced {
            session_id: "chat".to_owned(),
            queue: state["turnQueue"].clone(),
        },
    );

    state["session"]["status"] = json!({"type":"idle"});
    state["turns"][1]["status"] = json!("completed");
    state["turnQueue"]["items"] = json!([]);
    state["eventId"] = json!(3);
    drop(
        core.shared
            .store
            .load(state.clone(), vw_session::LoadKind::Replace)
            .unwrap(),
    );
    crate::queue_return::observe(
        &core.shared,
        &vw_session::Change::QueueReplaced {
            session_id: "chat".to_owned(),
            queue: state["turnQueue"].clone(),
        },
    );
    let promotion_gap = not_free(&core.shared, "chat");

    state["turns"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"next","status":"in_progress"}));
    state["eventId"] = json!(4);
    let later_started = snapshot(&state, vw_session::LoadKind::Replace);

    state["turns"][2]["status"] = json!("completed");
    state["eventId"] = json!(5);
    let later_completed = snapshot(&state, vw_session::LoadKind::Replace);
    core.shutdown().await;
    peer.abort();
    let _ = peer.await;
    assert_eq!(
        promotion_gap,
        Some(Why::Working),
        "completion of the preceding queued turn cannot settle the context promotion gap"
    );
    assert_eq!(
        later_started,
        Some(Why::Working),
        "a later turn must finish before the refresh"
    );
    assert_eq!(
        later_completed, None,
        "a later completed turn permits the idle refresh"
    );
}

#[tokio::test]
async fn an_unrelated_completed_turn_does_not_settle_an_acknowledged_prompt() {
    let core = crate::offline_core::start("instruction-queue-unknown-receipt").await;
    let peer = bind_queue_peer(&core, (0, 1), false);
    let mut state = json!({
        "session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},
        "turns":[{"id":"prior","status":"completed"}],
        "turnQueue":{"items":[],"paused":false},
        "history":[],
        "eventId":1,
    });
    drop(
        core.shared
            .store
            .load(state.clone(), vw_session::LoadKind::New)
            .unwrap(),
    );
    enqueue_without_receipt(&core).await;
    let pending = not_free(&core.shared, "chat");
    state["turns"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"later","status":"completed","queueItemId":"another-item"}));
    state["eventId"] = json!(2);
    drop(
        core.shared
            .store
            .load(state, vw_session::LoadKind::Replace)
            .unwrap(),
    );
    let later_completed = not_free(&core.shared, "chat");
    core.shutdown().await;
    peer.abort();
    let _ = peer.await;
    assert_eq!(
        pending,
        Some(Why::Working),
        "the empty view must preserve unknown queued work"
    );
    assert_eq!(
        later_completed,
        Some(Why::Working),
        "an unrelated terminal turn cannot settle an acknowledged prompt"
    );
}

#[tokio::test]
async fn an_acknowledged_queue_item_without_a_matching_turn_leaves_with_its_channel() {
    let core = crate::offline_core::start("instruction-queue-lost-channel").await;
    let peer = bind_queue_peer(&core, (0, 1), false);
    let mut state = json!({
        "session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},
        "turns":[{"id":"prior","status":"completed"}],
        "turnQueue":{"items":[],"paused":false},
        "history":[],
        "eventId":1,
    });
    drop(
        core.shared
            .store
            .load(state.clone(), vw_session::LoadKind::New)
            .unwrap(),
    );
    enqueue_without_receipt(&core).await;
    let pending = not_free(&core.shared, "chat");

    let replacement_peer = bind_queue_peer(&core, (0, 2), false);
    state["eventId"] = json!(2);
    drop(
        core.shared
            .store
            .load(state, vw_session::LoadKind::Replace)
            .unwrap(),
    );
    let after_replacement = not_free(&core.shared, "chat");
    enqueue_without_receipt(&core).await;
    let disconnected = json!({
        "turns":[{"id":"prior","status":"completed","queueItemId":"accepted-queue-item"}],
        "turnQueue":{"items":[],"paused":false},
    });
    assert!(
        !core
            .shared
            .queue_returns
            .promotion_pending("chat", (0, 1), &disconnected)
    );
    core.shared
        .queue_returns
        .retire_prompt_channel("chat", (0, 1));
    let after_old_close = not_free(&core.shared, "chat");
    core.shutdown().await;
    replacement_peer.abort();
    let _ = replacement_peer.await;
    peer.abort();
    let _ = peer.await;
    assert_eq!(
        pending,
        Some(Why::Working),
        "the empty view must preserve unknown queued work"
    );
    assert_eq!(
        after_replacement, None,
        "an acknowledgement must not hold a replacement channel"
    );
    assert_eq!(
        after_old_close,
        Some(Why::Working),
        "an older close must preserve the newer acknowledgement"
    );
}

async fn enqueue_without_receipt(core: &crate::Core) {
    let reply = core.forward(
        Origin::Ui,
        "session/turn/enqueue",
        json!({"sessionId":"chat","entries":[{"role":"user","content":[{"type":"text","text":"fixture accepted input"}]}]}),
        None,
    ).await.unwrap();
    assert_eq!(reply.result["queueItemId"], "accepted-queue-item");
    assert_eq!(reply.user_entry_ids.len(), 1);
}

#[tokio::test]
async fn malformed_native_acknowledgements_cannot_grow_past_the_pinned_queue_limit() {
    let core = crate::offline_core::start("instruction-queue-receipt-cap").await;
    let peer = bind_queue_peer(&core, (0, 1), true);
    let state = json!({
        "session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},
        "turns":[{"id":"prior","status":"completed"}],
        "turnQueue":{"items":[],"paused":false},
        "history":[],
        "eventId":1,
    });
    drop(
        core.shared
            .store
            .load(state, vw_session::LoadKind::New)
            .unwrap(),
    );
    let params = json!({"sessionId":"chat","entries":[{"role":"user","content":[{"type":"text","text":"fixture accepted input"}]}]});
    for _ in 0..32 {
        let reply = core
            .forward(Origin::Ui, "session/turn/enqueue", params.clone(), None)
            .await
            .unwrap();
        assert!(reply.result["queueItemId"].as_str().is_some());
    }
    let over_limit = core
        .forward(Origin::Ui, "session/turn/enqueue", params, None)
        .await;
    core.shutdown().await;
    peer.abort();
    let _ = peer.await;
    assert_eq!(
        over_limit.unwrap_err().server_code.as_deref(),
        Some("conflict"),
        "an additional request must be refused before native acknowledgement"
    );
}

#[tokio::test]
async fn a_deferred_saved_instruction_refresh_warns_once_after_thirty_seconds() {
    let core = crate::offline_core::start("instruction-queue-notice").await;
    let peer = bind_queue_peer(&core, (0, 1), false);
    let state = json!({
        "session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},
        "turns":[{"id":"prior","status":"completed"}],
        "turnQueue":{"items":[],"paused":false},
        "history":[],
        "eventId":1,
    });
    drop(
        core.shared
            .store
            .load(state, vw_session::LoadKind::New)
            .unwrap(),
    );
    enqueue_without_receipt(&core).await;
    let mut events = core.shared.events.subscribe();
    let is_queue_warning = |event: &crate::CoreEvent| {
        matches!(event, crate::CoreEvent::Alert { session_id: Some(id), message, .. }
            if id == "chat" && message.contains("queued message"))
    };
    let notices = |events: &mut tokio::sync::broadcast::Receiver<crate::CoreEvent>| {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(is_queue_warning)
            .count()
    };
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(5)).await;
    core.shared.channels.instruction_saved(None);
    crate::recovery::close_idle(&core.shared);
    tokio::time::advance(std::time::Duration::from_secs(29)).await;
    crate::recovery::close_idle(&core.shared);
    let early = notices(&mut events);
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    let reported = tokio::time::timeout(std::time::Duration::from_millis(10), async {
        while let Ok(event) = events.recv().await {
            if is_queue_warning(&event) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    crate::recovery::close_idle(&core.shared);
    let repeated = notices(&mut events);
    let still_pending = not_free(&core.shared, "chat");
    tokio::time::resume();
    core.shutdown().await;
    peer.abort();
    let _ = peer.await;
    assert_eq!(early, 0);
    assert!(
        reported,
        "a prolonged deferral must warn the person in the same chat"
    );
    assert_eq!(repeated, 0);
    assert_eq!(
        still_pending,
        Some(Why::Working),
        "time alone must never release the receipt"
    );
}
