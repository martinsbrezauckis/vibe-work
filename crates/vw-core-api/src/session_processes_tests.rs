#![allow(clippy::unwrap_used)]

use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[test]
fn terminal_stop_result_requires_an_exact_nonempty_process_id() {
    assert!(!stop_record_confirmed(
        &json!({"status":"completed"}),
        &json!({})
    ));
    assert!(!stop_record_confirmed(
        &json!({"processId":"","status":"completed"}),
        &json!({"processId":""})
    ));
}

#[test]
fn a_stop_record_for_a_chat_that_is_not_open_has_the_shape_of_an_open_chats() {
    let params = json!({"sessionId":"owner","processId":"mine"});
    let record = detached_stop_record(&params).unwrap();
    assert!(stop_record_confirmed(&record, &params));
    assert_eq!(record, json!({"processId":"mine","status":"stopped"}));
    assert!(detached_stop_record(&json!({"sessionId":"owner"})).is_none());
    assert!(detached_stop_record(&json!({"sessionId":"owner","processId":""})).is_none());
}

#[test]
fn the_log_line_names_why_vibes_record_was_not_confirmed() {
    let params = json!({"sessionId":"owner","processId":"mine"});
    let reply = |result: Value| {
        Ok(Reply {
            result,
            client_user_message_id: None,
            user_entry_ids: Vec::new(),
            generation: None,
        })
    };
    assert_eq!(
        unconfirmed_cause(
            &reply(json!({"processId":"mine","status":"stopped"})),
            &params
        ),
        "confirmed"
    );
    assert_eq!(
        unconfirmed_cause(
            &reply(json!({"processId":"other","status":"stopped"})),
            &params
        ),
        "Vibe answered for another process"
    );
    assert!(
        unconfirmed_cause(
            &reply(json!({"processId":"mine","status":"running"})),
            &params
        )
        .contains("\"running\"")
    );
    let failed = Err(GateError::Transport(vw_rpc::RpcError::Timeout {
        method: BACKGROUND_STOP.into(),
        id: 7,
        after: Duration::from_secs(2),
    }));
    assert!(unconfirmed_cause(&failed, &params).contains("timed out"));
}

#[test]
fn the_record_read_requires_the_original_chat_and_its_terminal_process() {
    let params = json!({"sessionId":"owner","processId":"mine"});
    let mut state = json!({"session":{"id":"other"},"backgroundProcesses":[
        {"processId":"mine","status":"completed","exitCode":0}
    ]});
    assert!(terminal_stop_record(&state, &params).is_none());
    state["session"]["id"] = json!("owner");
    state["backgroundProcesses"][0]["processId"] = json!("other");
    assert!(terminal_stop_record(&state, &params).is_none());
    state["backgroundProcesses"][0]["processId"] = json!("mine");
    state["backgroundProcesses"][0]["status"] = json!("running");
    assert!(terminal_stop_record(&state, &params).is_none());
    state["backgroundProcesses"][0]["status"] = json!("completed");
    state["backgroundProcesses"][0]["exitCode"] = json!("not a code");
    assert!(terminal_stop_record(&state, &params).is_none());
}

#[tokio::test]
async fn stop_record_can_settle_after_the_runtime_loses_its_live_process() {
    let fixture = crate::feature_test_core::Fixture::new().await;
    let (client, server) = tokio::io::duplex(16_384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    fixture
        .core
        .shared
        .channels
        .bind_test_peer("owner", conn, (0, 1));
    let peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        let mut reads = 0;
        while let Ok(Ok(Some(line))) =
            tokio::time::timeout(std::time::Duration::from_secs(3), lines.next_line()).await
        {
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["params"]["sessionId"], "owner");
            let id = &request["id"];
            let response = match request["method"].as_str() {
                Some(BACKGROUND_STOP) if reads == 0 => {
                    assert_eq!(request["params"]["processId"], "mine");
                    json!({"jsonrpc":"2.0","id":id,"error":{
                        "code":"internal_error",
                        "message":"Background process is not attached to this runtime",
                        "data":{"harnessCode":"process_unavailable","details":{"process_id":"mine"}}
                    }})
                }
                Some("session/read") => {
                    reads += 1;
                    json!({"jsonrpc":"2.0","id":id,"result":{"state":{
                        "session":{"id":"owner"},
                        "backgroundProcesses":[
                            {"processId":"other","status":"completed"},
                            {"processId":"mine","status":"completed","exitCode":139}
                        ]
                    }}})
                }
                method => panic!("unexpected Stop record request: {method:?}"),
            };
            write
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
            if reads == 1 {
                break;
            }
        }
        reads
    });
    let params = json!({"sessionId":"owner","processId":"mine"});
    let result = fixture
        .core
        .confirm_background_stop(
            &params,
            fixture
                .core
                .shared
                .gate
                .call(BACKGROUND_STOP, params.clone(), None),
        )
        .await;
    fixture.finish().await;
    assert_eq!(
        result.unwrap().result,
        json!({"processId":"mine","status":"completed","exitCode":139})
    );
    assert_eq!(peer.await.unwrap(), 1);
}
