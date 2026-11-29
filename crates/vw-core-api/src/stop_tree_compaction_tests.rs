//! A compaction ending during Stop's lock decision must not let a same-chat send pass the native interrupt.
//! Uses a deterministic compaction pause and real duplex RPC, without proxy Stop acknowledgements.
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn compaction_ending_before_interrupt_keeps_same_chat_send_locked() {
    let core = Arc::new(crate::offline_core::start("simple-stop-compaction-lock").await);
    let session = "compaction-lock-race-chat";
    let _ = core
        .shared
        .store
        .load(
            json!({"session":{"id":session,"harness":"unified",
        "createdAt":1,"bumpedAt":1,"status":{"type":"running","activeTurnId":"turn-a"}},
        "eventId":0,"turns":[{"id":"turn-a","status":"in_progress"}],"history":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer(session, conn, (0, 1));
    let held = core.shared.plugin_refresh.lock(session).await;
    crate::stops::note_compaction(&core.shared, session, true);
    let (observed, resume) = crate::dispatch_compaction::test_hook::pause(session);
    let stopper = Arc::clone(&core);
    let stop = tokio::spawn(async move {
        crate::stop_tree::stop_with(&stopper, session, async {
            Err::<(), _>(crate::CoreError::new(
                crate::ErrorCode::Denied,
                "fixture callback ended",
            ))
        })
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), observed)
        .await
        .unwrap()
        .unwrap();
    crate::stops::note_compaction(&core.shared, session, false);
    drop(held);
    resume.send(()).unwrap();
    let (read, mut write) = tokio::io::split(server);
    let mut lines = BufReader::new(read).lines();
    let request: Value = serde_json::from_str(
        &tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(request["method"], "turn/interrupt");
    let overtaking = tokio::time::timeout(
        Duration::from_millis(100),
        core.shared.plugin_refresh.lock(session),
    )
    .await;
    let locked = overtaking.is_err();
    drop(overtaking);
    let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{"accepted":true}});
    write
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
    // Complete the duplex peer's stream close acknowledgement as a real channel would.
    drop(write);
    drop(lines);
    let result = tokio::time::timeout(Duration::from_secs(2), stop)
        .await
        .unwrap()
        .unwrap();
    core.shutdown().await;
    assert!(
        locked,
        "same-chat send passed Stop after compaction ended but before native confirmation"
    );
    assert!(result.is_err_and(|error| error.message == "fixture callback ended"));
}
