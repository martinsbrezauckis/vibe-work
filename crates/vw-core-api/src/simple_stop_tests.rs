//! Stop waits for Vibe's RPC answer within its existing deadline. Exercises the real RPC path.
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn a_terminal_event_does_not_replace_the_native_stop_reply() {
    let core = Arc::new(crate::offline_core::start("simple-stop-native-answer").await);
    let _ = core
        .shared
        .store
        .load(
            json!({"session":{"id":"chat-a","harness":"unified",
        "createdAt":1,"bumpedAt":1,"status":{"type":"running","activeTurnId":"turn-a"}},
        "eventId":0,"turns":[{"id":"turn-a","status":"in_progress"}],"history":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer("chat-a", conn, (0, 1));
    let stopper = Arc::clone(&core);
    let (answered_tx, mut answered_rx) = tokio::sync::oneshot::channel();
    let mut stop = tokio::spawn(async move {
        crate::stop_tree::stop_with(&stopper, "chat-a", async move {
            let _ = answered_tx.send(());
            Err::<(), _>(crate::CoreError::new(
                crate::ErrorCode::Denied,
                "fixture answer",
            ))
        })
        .await
    });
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
    let event = json!({"jsonrpc":"2.0","method":"turn/completed","params":{
        "sessionId":"chat-a","eventId":1,"turn":{"id":"turn-a","status":"interrupted"}}});
    write
        .write_all(format!("{event}\n").as_bytes())
        .await
        .unwrap();
    let premature = tokio::time::timeout(Duration::from_millis(250), &mut answered_rx)
        .await
        .is_ok();
    let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{"accepted":true}});
    write
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
    // Complete the duplex peer's stream close acknowledgement as a real channel would.
    drop(write);
    drop(lines);
    let result = tokio::time::timeout(Duration::from_secs(2), &mut stop)
        .await
        .unwrap()
        .unwrap();
    core.shutdown().await;
    assert!(
        !premature,
        "a terminal event replaced Vibe's native Stop confirmation"
    );
    assert!(result.is_err_and(|error| error.message == "fixture answer"));
}
