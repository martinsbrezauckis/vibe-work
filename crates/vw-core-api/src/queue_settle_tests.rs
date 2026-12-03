//! A claim whose settling read failed must not wedge the chat: the next Resume or hand-back
//! runs one bound, ordered read and settles it. Nothing is sent or dropped by that read.
use crate::{CoreError, Origin};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Independent peer behaviours keep each scenario readable"
)]
struct Peer {
    paused: Mutex<bool>,
    drop_reads: Mutex<usize>,
    abandon_pauses: bool,
    abandon_hang: bool,
    lose_first_resume: bool,
    resume_delivers: bool,
    resumes: Mutex<usize>,
    removed: Mutex<Vec<String>>,
    read_queue: Option<Value>,
}

fn start_peer(
    core: &crate::Core,
    key: (u64, u64),
    state: &Arc<Peer>,
) -> tokio::task::JoinHandle<()> {
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let config = vw_rpc::ConnectionConfig {
        default_timeout: Duration::from_millis(200),
        ..Default::default()
    };
    let conn = vw_rpc::ConnectionBuilder::new(config).start(read, write);
    core.shared.channels.bind_test_peer("chat", conn, key);
    let state = state.clone();
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let msg: Value = serde_json::from_str(&line).unwrap();
            let id = msg["id"].clone();
            let method = msg["method"].as_str().unwrap_or_default();
            match method {
                "session/turn/queue/read" => {
                    let mut drop = state.drop_reads.lock().unwrap();
                    if *drop > 0 {
                        *drop -= 1;
                        continue;
                    }
                }
                "session/turn/queue/resume" => {
                    let first = {
                        let mut count = state.resumes.lock().unwrap();
                        *count += 1;
                        *count == 1
                    };
                    if state.resume_delivers || !first {
                        *state.paused.lock().unwrap() = false;
                    }
                    if first && state.lose_first_resume {
                        continue;
                    }
                }
                "session/turn/queue/edit/abandon" if state.abandon_hang => continue,
                "session/turn/queue/edit/abandon" if state.abandon_pauses => {
                    *state.paused.lock().unwrap() = true;
                }
                "fixture/late-abandon" => {
                    // The abandon that already timed out is applied late, in its own task.
                    *state.paused.lock().unwrap() = true;
                    let pause = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":1,"queue":{"paused":true,"items":[{"id":"q1","entries":[]}]}}});
                    write
                        .write_all(format!("{pause}\n").as_bytes())
                        .await
                        .unwrap();
                }
                "fixture/stop" => *state.paused.lock().unwrap() = true,
                "session/turn/queue/remove" => state
                    .removed
                    .lock()
                    .unwrap()
                    .push(msg["params"]["queueItemId"].as_str().unwrap().to_owned()),
                _ => {}
            }
            let result = if method == "session/turn/queue/read" {
                let paused = *state.paused.lock().unwrap();
                json!({"queue": state.read_queue.clone().unwrap_or_else(||
                    json!({"paused":paused,"items":[{"id":"q1","entries":[]}]}))})
            } else {
                json!({})
            };
            write
                .write_all(
                    format!("{}\n", json!({"jsonrpc":"2.0","id":id,"result":result})).as_bytes(),
                )
                .await
                .unwrap();
        }
    })
}

async fn core_with_chat(name: &str) -> crate::Core {
    let core = crate::offline_core::start(name).await;
    let _ = core.shared.store.load(json!({"session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},"entries":[],"turns":[]}), vw_session::LoadKind::New);
    core
}

async fn resume(core: &crate::Core) -> Result<vw_gate::Reply, CoreError> {
    core.forward(
        Origin::Ui,
        "session/turn/queue/resume",
        json!({"sessionId":"chat"}),
        None,
    )
    .await
}

async fn abandon(core: &crate::Core) {
    core.forward(
        Origin::Ui,
        "session/turn/queue/edit/abandon",
        json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"}),
        None,
    )
    .await
    .unwrap();
}

async fn hand_back(core: &crate::Core) {
    crate::queue_return::return_items(
        core.shared.clone(),
        "chat".into(),
        vec![json!({"id":"q1","entries":[]})],
    )
    .await;
}

/// F1: the post-reply read of an abandon failed, so its ticket is unconfirmed.
async fn check_unsettled_abandon_then_resume(abandon_pauses: bool) {
    let core = core_with_chat("queue-settle-abandon-resume").await;
    let state = Arc::new(Peer {
        abandon_pauses,
        drop_reads: Mutex::new(1),
        paused: Mutex::new(true),
        ..Peer::default()
    });
    let peer = start_peer(&core, (0, 101), &state);
    abandon(&core).await;
    let next = resume(&core).await;
    assert!(
        next.is_ok(),
        "an unsettled abandon ticket must not block a plain Resume: {next:?}"
    );
    assert_eq!(*state.resumes.lock().unwrap(), 1);
    core.shutdown().await;
    peer.abort();
}

#[tokio::test]
async fn unsettled_paused_abandon_does_not_block_a_plain_resume() {
    check_unsettled_abandon_then_resume(true).await;
}

#[tokio::test]
async fn unsettled_unpaused_abandon_does_not_block_a_plain_resume() {
    check_unsettled_abandon_then_resume(false).await;
}

#[tokio::test]
async fn channel_replacement_drops_an_unsettled_abandon_ticket() {
    let core = core_with_chat("queue-settle-replace").await;
    let first = Arc::new(Peer {
        abandon_pauses: true,
        drop_reads: Mutex::new(1),
        paused: Mutex::new(true),
        ..Peer::default()
    });
    let old = start_peer(&core, (0, 102), &first);
    abandon(&core).await;
    let second = Arc::new(Peer {
        paused: Mutex::new(true),
        drop_reads: Mutex::new(100),
        ..Peer::default()
    });
    let new = start_peer(&core, (0, 103), &second);
    let next = resume(&core).await;
    assert!(
        next.is_ok(),
        "a replaced channel must not keep the old abandon ticket: {next:?}"
    );
    assert_eq!(*second.resumes.lock().unwrap(), 1);
    core.shutdown().await;
    old.abort();
    new.abort();
}

#[tokio::test]
async fn hand_back_settles_an_unsettled_abandon_ticket_first() {
    let core = core_with_chat("queue-settle-handback").await;
    let state = Arc::new(Peer {
        drop_reads: Mutex::new(1),
        ..Peer::default()
    });
    let peer = start_peer(&core, (0, 104), &state);
    abandon(&core).await; // queue stays unpaused; the post-reply read was lost
    hand_back(&core).await; // stale announcement: its read settles the ticket
    assert!(state.removed.lock().unwrap().is_empty());
    core.shared
        .channels
        .request("fixture/stop", json!({"sessionId":"chat"}))
        .await
        .unwrap();
    hand_back(&core).await;
    assert_eq!(
        *state.removed.lock().unwrap(),
        vec!["q1"],
        "the later Stop must hand the item back"
    );
    core.shutdown().await;
    peer.abort();
}

/// F2: a lost Resume reply whose reconcile read also failed, then a plain Resume.
#[tokio::test]
async fn failed_reconcile_read_does_not_block_the_next_plain_resume() {
    let core = core_with_chat("queue-settle-resume").await;
    let state = Arc::new(Peer {
        lose_first_resume: true,
        resume_delivers: false,
        drop_reads: Mutex::new(1),
        paused: Mutex::new(true),
        ..Peer::default()
    });
    let peer = start_peer(&core, (0, 105), &state);
    assert!(resume(&core).await.is_err(), "reply was lost");
    let next = resume(&core).await;
    assert!(
        next.is_ok(),
        "a plain Resume must settle the old claim first: {next:?}"
    );
    assert_eq!(
        *state.resumes.lock().unwrap(),
        2,
        "only explicit Resumes send"
    );
    core.shared
        .channels
        .request("fixture/stop", json!({"sessionId":"chat"}))
        .await
        .unwrap();
    hand_back(&core).await;
    assert_eq!(*state.removed.lock().unwrap(), vec!["q1"]);
    core.shutdown().await;
    peer.abort();
}

/// F3: when the claim still cannot be settled, say so; the queue is not "already resuming".
#[tokio::test]
async fn unsettleable_claim_is_refused_with_its_own_sentence() {
    let core = core_with_chat("queue-settle-refusal").await;
    let state = Arc::new(Peer {
        lose_first_resume: true,
        drop_reads: Mutex::new(100),
        paused: Mutex::new(true),
        ..Peer::default()
    });
    let peer = start_peer(&core, (0, 106), &state);
    assert!(resume(&core).await.is_err());
    let refused = resume(&core).await.unwrap_err();
    assert!(
        !refused.message.contains("already resuming"),
        "{}",
        refused.message
    );
    assert!(
        refused.message.contains("could not be checked"),
        "{}",
        refused.message
    );
    assert_eq!(
        *state.resumes.lock().unwrap(),
        1,
        "a refused Resume sends nothing"
    );
    core.shutdown().await;
    peer.abort();
}

/// F4: an abandon that timed out is not ordered against an unpaused read, so that read cannot
/// retire its ticket; the late pause must not hand the unchosen item back.
#[tokio::test]
async fn unpaused_read_does_not_retire_a_timed_out_abandon() {
    let core = core_with_chat("queue-settle-late-abandon").await;
    let state = Arc::new(Peer {
        abandon_hang: true,
        ..Peer::default()
    });
    let peer = start_peer(&core, (0, 107), &state);
    let mut events = core.subscribe(None);
    let timed_out = core
        .forward(
            Origin::Ui,
            "session/turn/queue/edit/abandon",
            json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"}),
            None,
        )
        .await;
    assert!(timed_out.is_err(), "the abandon reply timed out");
    hand_back(&core).await; // reads an unpaused queue: must not retire the ticket
    core.shared
        .channels
        .request("fixture/late-abandon", json!({"sessionId":"chat"}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while core.shared.store.view("chat").unwrap().state["turnQueue"]["paused"] != true {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the late pause reached the store");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        state.removed.lock().unwrap().is_empty(),
        "the unchosen item must not be removed: {:?}",
        state.removed.lock().unwrap()
    );
    let returned = tokio::time::timeout(Duration::from_millis(100), async {
        loop {
            if let Some(crate::CoreEvent::QueueReturned { .. }) = events.next().await {
                break;
            }
        }
    })
    .await;
    assert!(returned.is_err(), "abandon is not Stop");
    core.shutdown().await;
    peer.abort();
}

/// F5: a dropped forward future leaves nothing pending.
#[tokio::test]
async fn dropped_abandon_forward_does_not_stay_pending() {
    let core = core_with_chat("queue-settle-drop-abandon").await;
    let state = Arc::new(Peer {
        abandon_hang: true,
        paused: Mutex::new(true),
        ..Peer::default()
    });
    let peer = start_peer(&core, (0, 108), &state);
    let caller = core.clone();
    let task = tokio::spawn(async move {
        let _ = caller
            .forward(
                Origin::Ui,
                "session/turn/queue/edit/abandon",
                json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"}),
                None,
            )
            .await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    task.abort();
    let _ = task.await;
    let next = resume(&core).await;
    assert!(
        next.is_ok(),
        "a dropped abandon must not wedge Resume: {next:?}"
    );
    core.shutdown().await;
    peer.abort();
}

#[tokio::test]
async fn dropped_resume_forward_does_not_stay_resuming() {
    let core = core_with_chat("queue-settle-drop-resume").await;
    let state = Arc::new(Peer {
        lose_first_resume: true,
        paused: Mutex::new(true),
        ..Peer::default()
    });
    let peer = start_peer(&core, (0, 109), &state);
    let caller = core.clone();
    let task = tokio::spawn(async move {
        let _ = resume(&caller).await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    task.abort();
    let _ = task.await;
    let next = resume(&core).await;
    assert!(
        next.is_ok(),
        "a dropped Resume must not stay 'already resuming': {next:?}"
    );
    assert_eq!(
        *state.resumes.lock().unwrap(),
        2,
        "only explicit Resumes send"
    );
    core.shutdown().await;
    peer.abort();
}

async fn check_hand_back_shape(queue: Value, invalidate_generation: bool, accepted: bool) {
    let core = core_with_chat("queue-wire-shape").await;
    let state = Arc::new(Peer {
        read_queue: Some(queue),
        ..Peer::default()
    });
    let peer = start_peer(&core, (0, 110), &state);
    let mut events = core.subscribe(None);
    let item = json!({"id":"q1","entries":[]});
    let worker =
        crate::queue_return::return_items(core.shared.clone(), "chat".into(), vec![item.clone()]);
    if invalidate_generation {
        core.shared.queue_returns.channel_replaced("chat");
    }
    worker.await;
    if !invalidate_generation {
        // A repeated paused announcement must not hand the same item back twice.
        hand_back(&core).await;
    }
    let mut returned = Vec::new();
    while let Some(event) = events.try_next() {
        if let crate::CoreEvent::QueueReturned { session_id, items } = event {
            assert_eq!(session_id, "chat");
            returned.push(items);
        }
    }
    let removed = state.removed.lock().unwrap().clone();
    let resumes = *state.resumes.lock().unwrap();
    core.shutdown().await;
    peer.abort();
    assert_eq!(resumes, 0, "hand-back never resumes or sends a queue");
    assert_eq!(removed, if accepted { vec!["q1"] } else { vec![] });
    assert_eq!(returned, if accepted { vec![vec![item]] } else { vec![] });
}

#[tokio::test]
async fn omitted_editing_returns_waiting_item_once() {
    check_hand_back_shape(
        json!({"paused":true,"items":[{"id":"q1","entries":[]}]}),
        false,
        true,
    )
    .await;
}

#[tokio::test]
async fn explicit_null_editing_returns_waiting_item_once() {
    check_hand_back_shape(
        json!({"paused":true,"editing":null,"items":[{"id":"q1","entries":[]}]}),
        false,
        true,
    )
    .await;
}

#[tokio::test]
async fn an_active_editor_keeps_its_waiting_item() {
    check_hand_back_shape(
        json!({"paused":true,"editing":{"queueItemId":"q1"},"items":[{"id":"q1","entries":[]}]}),
        false,
        false,
    )
    .await;
}

#[tokio::test]
async fn an_unpaused_queue_is_not_handed_back() {
    check_hand_back_shape(
        json!({"paused":false,"items":[{"id":"q1","entries":[]}]}),
        false,
        false,
    )
    .await;
}

#[tokio::test]
async fn malformed_queue_reads_are_not_handed_back() {
    for queue in [
        Value::Null,
        json!([]),
        json!("queue"),
        json!({}),
        json!({"paused":true}),
    ] {
        check_hand_back_shape(queue, false, false).await;
    }
}

#[tokio::test]
async fn a_stale_generation_cannot_take_a_waiting_item() {
    check_hand_back_shape(
        json!({"paused":true,"items":[{"id":"q1","entries":[]}]}),
        true,
        false,
    )
    .await;
}

#[tokio::test]
async fn items_absent_from_the_ordered_read_are_not_removed() {
    check_hand_back_shape(
        json!({"paused":true,"items":[{"id":"q2","entries":[]}]}),
        false,
        false,
    )
    .await;
}
