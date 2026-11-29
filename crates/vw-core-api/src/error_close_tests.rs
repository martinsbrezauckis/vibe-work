//! Two multiplexed chats: a failed close must give another chat's Apply a bounded, actionable error.
//! Uses an in-memory peer and the production RPC transport, without a Vibe process.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use vw_rpc::{ConnectionConfig, MultiplexerBuilder};

use super::{CoreError, ErrorCode};

#[tokio::test]
async fn another_chats_failed_close_gives_instruction_apply_a_retriable_result() {
    let (client, server) = tokio::io::duplex(16_384);
    let (read, write) = tokio::io::split(client);
    let mux = MultiplexerBuilder::new(ConnectionConfig {
        interrupt_before_close: true,
        close_timeout: Duration::from_millis(100),
        exit_grace: Duration::ZERO,
        ..ConnectionConfig::default()
    })
    .start(read, write);
    let (read, mut write) = tokio::io::split(server);
    let mut lines = BufReader::new(read).lines();

    let chat_a = mux.open_channel().unwrap();
    let chat_b = mux.open_channel().unwrap();
    for (chat, id) in [(&chat_a, "chat-a"), (&chat_b, "chat-b")] {
        let start = tokio::spawn({
            let chat = chat.clone();
            async move { chat.request("session/start", json!({})).await }
        });
        let frame: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let reply = json!({"channelId":frame["channelId"],"message":{"jsonrpc":"2.0",
            "id":frame["message"]["id"],"result":{"state":{"session":{"id":id,
                "status":{"type":"idle"}}}}}});
        write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
        start.await.unwrap().unwrap();
    }

    let close = tokio::spawn(async move { chat_a.close_input().await });
    let read: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(read["message"]["method"], "session/read");
    let running = json!({"channelId":read["channelId"],"message":{"jsonrpc":"2.0",
        "id":read["message"]["id"],"result":{"state":{"session":{"id":"chat-a",
            "status":{"type":"running","activeTurnId":"turn-a"}}}}}});
    write
        .write_all(format!("{running}\n").as_bytes())
        .await
        .unwrap();
    let interrupt: Value =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(interrupt["message"]["method"], "turn/interrupt");

    let apply = tokio::spawn(async move {
        chat_b
            .request("loops/list", json!({"sessionId":"chat-b"}))
            .await
    });
    let inventory: Value =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(inventory["message"]["method"], "loops/list");
    assert_eq!(inventory["channelId"], "2");
    // The first chat never answers its interrupt. The second chat's valid Apply inventory
    // is in flight when the shared process is ended by the close deadline.
    let error = tokio::time::timeout(Duration::from_secs(2), apply)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    close.await.unwrap();
    let mapped = CoreError::from_gate("loops/list", &vw_gate::GateError::Transport(error));
    assert_eq!(mapped.code, ErrorCode::ServerUnavailable);
    assert_eq!(mapped.method.as_deref(), Some("loops/list"));
    assert!(
        mapped.message.contains("Try again when Vibe reconnects"),
        "{mapped:?}"
    );
}
