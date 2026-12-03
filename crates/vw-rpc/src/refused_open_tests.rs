//! Refused attaching requests must close politely only when the error proves no attachment.
use std::time::Duration;

use serde_json::{Value, json};

use super::close_tests::pair;

async fn refused(method: &'static str, error: Value, harmless: bool) {
    refused_with_result(method, error, None, harmless).await;
}

async fn refused_with_result(
    method: &'static str,
    error: Value,
    result: Option<Value>,
    harmless: bool,
) {
    let (mux, mut peer) = pair();
    let conn = mux.open_channel().unwrap();
    let request = tokio::spawn({
        let conn = conn.clone();
        async move { conn.request(method, json!({})).await }
    });
    let frame = peer.next().await;
    let mut response = json!({"channelId":frame["channelId"], "message":{
        "jsonrpc":"2.0", "id":frame["message"]["id"], "error":error
    }});
    if let Some(result) = result {
        response["message"]["result"] = result;
    }
    peer.send(response).await;
    assert!(request.await.unwrap().is_err());
    let close = tokio::spawn(async move { conn.close_input().await });
    if harmless {
        let frame = tokio::select! {
            frame = peer.next() => frame,
            death = mux.closed() => panic!("harmless refusal ended the server: {death:?}"),
        };
        assert_eq!(frame["message"], Value::Null);
        peer.send(frame).await;
        close.await.unwrap();
        assert!(mux.death().is_none());
    } else {
        let death = tokio::time::timeout(Duration::from_secs(2), mux.closed())
            .await
            .unwrap();
        assert_eq!(death.cause.kind(), "wedged");
        assert!(
            tokio::time::timeout(Duration::from_millis(40), peer.next())
                .await
                .is_err()
        );
        close.await.unwrap();
    }
}

async fn harmless_on_opens(error: Value) {
    for method in ["session/start", "session/resume", "session/continue"] {
        refused(method, error.clone(), true).await;
    }
}

#[tokio::test]
async fn configuration_refusal_closes_politely() {
    harmless_on_opens(json!({"code":"invalid_params", "message":"Cannot load the Vibe config. tools: tools.bash: permission 'bogus' is not one of 'always', 'never', 'ask'.", "data":{"kind":"configuration"}})).await;
}

#[tokio::test]
async fn missing_session_closes_politely() {
    harmless_on_opens(json!({"code":"not_found", "message":"Session not found: 0f3a6b1e-5c2d-4e7f-8a90-123456789abc", "data":null})).await;
}

#[tokio::test]
async fn busy_session_closes_politely() {
    harmless_on_opens(json!({"code":"conflict", "message":"Session is already open: 90493b92-f8cb-90de-5f2c-f4d4f5a653fd", "data":{"harnessCode":"session_busy", "details":{"session_id":"90493b92-f8cb-90de-5f2c-f4d4f5a653fd"}}})).await;
}

#[tokio::test]
async fn missing_session_without_data_closes_politely() {
    harmless_on_opens(json!({"code":"not_found", "message":"Session not found: 0f3a6b1e-5c2d-4e7f-8a90-123456789abc"})).await;
}

#[tokio::test]
async fn unsupported_callback_kinds_still_kills() {
    refused("session/resume", json!({"code":"invalid_params", "message":"Client does not support open callback kinds: approval", "data":{"missingCallbackKinds":["approval"]}}), false).await;
}

#[tokio::test]
async fn internal_error_still_kills() {
    refused(
        "session/start",
        json!({"code":"internal_error", "message":"internal error", "data":{"exceptionType":"ValueError"}}),
        false,
    )
    .await;
}

#[tokio::test]
async fn unknown_code_still_kills() {
    refused(
        "session/continue",
        json!({"code":"future_error", "message":"unknown"}),
        false,
    )
    .await;
}

#[tokio::test]
async fn configuration_error_on_other_attaching_methods_still_kills() {
    for method in ["session/rewind", "session/history/clear", "session/fork"] {
        refused(method, json!({"code":"invalid_params", "message":"Cannot load the Vibe config. tools: tools.bash: permission 'bogus' is not one of 'always', 'never', 'ask'.", "data":{"kind":"configuration"}}), false).await;
    }
}

#[tokio::test]
async fn unexpected_error_field_still_kills() {
    refused(
        "session/resume",
        json!({"code":"not_found", "message":"missing", "unexpected":true}),
        false,
    )
    .await;
}

#[tokio::test]
async fn contradictory_success_and_error_still_kills() {
    refused_with_result(
        "session/resume",
        json!({"code":"not_found", "message":"Session not found: 0f3a6b1e-5c2d-4e7f-8a90-123456789abc", "data":null}),
        Some(json!({"state":{"session":{"id":"attached"}}})),
        false,
    ).await;
}

#[tokio::test]
async fn malformed_and_other_conflicts_still_kill() {
    for error in [
        json!({"code":"not_found"}),
        json!({"code":"invalid_params", "message":3, "data":{"kind":"configuration"}}),
        json!({"code":"conflict", "message":"A turn is already running: turn-f02c65b37d00e8b060a78de208804013", "data":{"activeTurnId":"turn-f02c65b37d00e8b060a78de208804013"}}),
        json!({"code":"conflict", "message":"A turn is already running", "data":{"harnessCode":"turn_busy"}}),
        json!({"code":"conflict", "message":"Session is already open"}),
        Value::Null,
    ] {
        refused("session/resume", error, false).await;
    }
}
