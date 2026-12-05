//! The native callback path requires the authenticated hook's own-tool receipt.
use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn receiptless_own_tool_callback_is_denied_before_any_card() {
    let fixture = crate::feature_test_core::Fixture::new().await;
    fixture.load("chat", &fixture.root.join("project"), &[], true);
    let shared = fixture.core.shared.clone();
    let (client, server) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(client);
    let connection =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer("chat", connection, (0, 1));
    let slot = Arc::new(OnceLock::new());
    assert!(slot.set(Arc::downgrade(&shared)).is_ok());
    let handler = callback_handler(slot);
    let card = json!({"id":"approval-call-12345678", "callbackId":"approval-call-12345678", "sessionId":"chat", "detail":{
        "kind":"approval", "requiredPermissions":[], "choices":["approve","approve_for_session","deny"],
        "effect":{"kind":"tool", "toolName":"mcp_vw.process_start", "input":{"command":"echo hi", "cwd":"/work"}}}});
    let request = ServerRequest {
        id: json!(1),
        method: "callback/call".into(),
        params: json!({"callback":card}),
        channel_id: Some(1),
    };
    let ack = handler(request).await.unwrap();
    assert_eq!(ack["accepted"], true);
    let (read, mut write) = tokio::io::split(server);
    let mut lines = BufReader::new(read).lines();
    let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let message: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(message["method"], "callback/result");
    assert_eq!(
        message["params"]["result"]["output"]["decision"]["type"],
        "deny"
    );
    assert_eq!(
        message["params"]["result"]["output"]["feedback"],
        "This tool needs its pre-tool hook decision."
    );
    assert_eq!(fixture.core.asks(), [] as [vw_ask::Ask; 0]);
    assert_eq!(shared.ask_grants.list(), [] as [vw_ask::SessionGrant; 0]);
    let reply = json!({"jsonrpc":"2.0", "id":message["id"], "result":{}});
    write
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
    drop(shared);
    fixture.finish().await;
}

#[tokio::test]
async fn mismatched_callback_registration_returns_a_wire_error_without_an_ask() {
    let fixture = crate::feature_test_core::Fixture::new().await;
    let shared = fixture.core.shared.clone();
    let slot = Arc::new(OnceLock::new());
    assert!(slot.set(Arc::downgrade(&shared)).is_ok());
    let (client, server) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(client);
    let connection = vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default())
        .handler("callback/call", callback_handler(slot))
        .start(read, write);
    let (read, mut write) = tokio::io::split(server);
    let request = json!({
        "jsonrpc": "2.0", "id": 7, "method": "callback/call",
        "params": {"callback": {
            "id": "approval-one", "callbackId": "approval-other", "sessionId": "chat",
            "detail": {"kind": "approval", "choices": ["approve", "deny"]}
        }}
    });
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut lines = BufReader::new(read).lines();
    let line = tokio::time::timeout(std::time::Duration::from_secs(2), lines.next_line())
        .await
        .expect("the server must receive a response without waiting for a card answer")
        .unwrap()
        .unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        response,
        json!({"jsonrpc": "2.0", "id": 7, "error": {
            "code": "invalid_params", "message": "not a callback entry: callback.callbackId must equal callback.id"
        }})
    );
    assert_eq!(shared.gate.open_callbacks().len(), 0);
    assert_eq!(fixture.core.asks().len(), 0);
    drop(connection);
    drop(shared);
    fixture.finish().await;
}
