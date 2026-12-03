//! Successful own-session deletion detaches its idle runtime before channel teardown.
//! Exercises the production multiplex transport with the in-memory peer, including adverse receipts.
use super::close_tests::{attached, pair};
use serde_json::{Value, json};

#[tokio::test]
async fn deleting_idle_attachment_keeps_shared_process_alive() {
    let (mux, mut peer) = pair();
    let one = attached(&mux, &mut peer, "deleted").await;
    let two = attached(&mux, &mut peer, "other").await;
    let delete = tokio::spawn({
        let one = one.clone();
        async move {
            one.request("session/delete", json!({"sessionId":"deleted"}))
                .await
        }
    });
    let frame = peer.next().await;
    peer.reply(&frame, json!({})).await;
    delete.await.unwrap().unwrap();
    let close = tokio::spawn(async move { one.close_input().await });
    let frame = peer.next().await;
    if frame["message"]["method"] == "session/read" {
        peer.send(json!({"channelId":frame["channelId"], "message":{
            "jsonrpc":"2.0", "id":frame["message"]["id"],
            "error":{"code":"not_found","message":"Session not found"}
        }}))
        .await;
        close.await.unwrap();
        assert!(
            mux.death().is_none(),
            "idle delete must not kill shared process"
        );
    } else {
        assert_eq!(frame["message"], Value::Null);
        peer.send(frame).await;
        close.await.unwrap();
        assert!(mux.death().is_none());
    }
    assert!(two.death().is_none());
}

#[tokio::test]
async fn delete_receipt_requires_the_attached_session_and_success() {
    for params in [
        json!({}),
        json!({"sessionId":""}),
        json!({"sessionId":"other"}),
        json!({"sessionId":"session-1"}),
    ] {
        let (mux, mut peer) = pair();
        let conn = attached(&mux, &mut peer, "session-1").await;
        let delete = tokio::spawn({
            let conn = conn.clone();
            let params = params.clone();
            async move { conn.request("session/delete", params).await }
        });
        let frame = peer.next().await;
        if params["sessionId"] == "session-1" {
            peer.send(json!({"channelId":frame["channelId"],"message":{
                "jsonrpc":"2.0","id":frame["message"]["id"],
                "error":{"code":"conflict","message":"A late turn started"}
            }}))
            .await;
            assert!(delete.await.unwrap().is_err());
        } else {
            peer.reply(&frame, json!({})).await;
            delete.await.unwrap().unwrap();
        }
        let close = tokio::spawn(async move { conn.close_input().await });
        let read = peer.next().await;
        assert_eq!(read["message"]["method"], "session/read");
        assert_eq!(read["message"]["params"]["sessionId"], "session-1");
        peer.reply(
            &read,
            json!({"state":{"session":{"id":"session-1","status":{"type":"idle"}}}}),
        )
        .await;
        let frame = peer.next().await;
        assert_eq!(frame["message"], Value::Null);
        peer.send(frame).await;
        close.await.unwrap();
        assert!(mux.death().is_none());
    }
}

#[tokio::test]
async fn successful_delete_fences_new_work_before_close_starts() {
    let (mux, mut peer) = pair();
    let conn = attached(&mux, &mut peer, "session-1").await;
    let delete = tokio::spawn({
        let conn = conn.clone();
        async move {
            conn.request("session/delete", json!({"sessionId":"session-1"}))
                .await
        }
    });
    let frame = peer.next().await;
    peer.reply(&frame, json!({})).await;
    delete.await.unwrap().unwrap();
    assert!(matches!(
        conn.request("turn/start", json!({"sessionId":"session-1"}))
            .await,
        Err(crate::RpcError::ServerDead(_))
    ));
    let close = tokio::spawn(async move { conn.close_input().await });
    let frame = peer.next().await;
    assert_eq!(frame["message"], Value::Null);
    peer.send(frame).await;
    close.await.unwrap();
    assert!(mux.death().is_none());
}

#[tokio::test]
async fn delete_does_not_hide_already_admitted_work() {
    let (mux, mut peer) = pair();
    let conn = attached(&mux, &mut peer, "session-1").await;
    let work = tokio::spawn({
        let conn = conn.clone();
        async move {
            conn.request("turn/start", json!({"sessionId":"session-1"}))
                .await
        }
    });
    assert_eq!(peer.next().await["message"]["method"], "turn/start");
    let delete = tokio::spawn({
        let conn = conn.clone();
        async move {
            conn.request("session/delete", json!({"sessionId":"session-1"}))
                .await
        }
    });
    let frame = peer.next().await;
    peer.reply(&frame, json!({})).await;
    delete.await.unwrap().unwrap();
    let close = tokio::spawn(async move { conn.close_input().await });
    let read = peer.next().await;
    assert_eq!(
        read["message"]["method"], "session/read",
        "unconfirmed admitted work still requires proof"
    );
    peer.send(json!({"channelId":read["channelId"],"message":{
        "jsonrpc":"2.0","id":read["message"]["id"],
        "error":{"code":"not_found","message":"Session not found"}
    }}))
    .await;
    close.await.unwrap();
    assert!(mux.death().is_some());
    assert!(work.await.unwrap().is_err());
}

#[tokio::test]
async fn last_handle_drop_after_delete_closes_its_detached_channel() {
    let (mux, mut peer) = pair();
    let conn = attached(&mux, &mut peer, "deleted").await;
    let other = attached(&mux, &mut peer, "other").await;
    let delete = tokio::spawn({
        let conn = conn.clone();
        async move {
            conn.request("session/delete", json!({"sessionId":"deleted"}))
                .await
        }
    });
    let frame = peer.next().await;
    peer.reply(&frame, json!({})).await;
    delete.await.unwrap().unwrap();
    drop(conn);
    let close = peer.next().await;
    assert_eq!(close["message"], Value::Null);
    peer.send(close).await;
    assert!(mux.death().is_none());
    assert!(other.death().is_none());
}

#[tokio::test]
async fn acknowledged_delete_resolves_an_already_running_close_read() {
    let (mux, mut peer) = pair();
    let conn = attached(&mux, &mut peer, "deleted").await;
    let other = attached(&mux, &mut peer, "other").await;
    let delete = tokio::spawn({
        let conn = conn.clone();
        async move {
            conn.request("session/delete", json!({"sessionId":"deleted"}))
                .await
        }
    });
    let deletion = peer.next().await;
    let closing = tokio::spawn({
        let conn = conn.clone();
        async move { conn.close_input().await }
    });
    let read = peer.next().await;
    assert_eq!(read["message"]["method"], "session/read");
    peer.reply(&deletion, json!({})).await;
    delete.await.unwrap().unwrap();
    peer.send(json!({"channelId":read["channelId"],"message":{
        "jsonrpc":"2.0","id":read["message"]["id"],
        "error":{"code":"not_found","message":"Session not found"}
    }}))
    .await;
    closing.await.unwrap();
    assert!(
        mux.death().is_none(),
        "a concurrent read cannot undo the deletion receipt"
    );
    let close = peer.next().await;
    assert_eq!(close["message"], Value::Null);
    peer.send(close).await;
    assert!(other.death().is_none());
}
