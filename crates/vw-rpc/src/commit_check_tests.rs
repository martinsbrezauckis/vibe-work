//! A refused commit check leaves nothing in flight: no frame is written and the channel is not
//! marked uncertain, so a later close does not abort the whole process. Also pins the order of a
//! checked request: in-flight permit, then the check, then the frame.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use super::close_tests::{Peer, attached, pair, pair_with_config};
use crate::error::RpcError;
use crate::{CommitCheck, ConnectionConfig};

fn refusing() -> CommitCheck<'static> {
    Box::new(|_commit: &mut dyn FnMut()| {
        Err(RpcError::Local {
            method: "turn/start".to_owned(),
            source: Box::new(std::io::Error::other("refused")),
        })
    })
}

async fn no_frame(peer: &mut Peer) {
    assert!(
        tokio::time::timeout(Duration::from_millis(100), peer.input.next_line())
            .await
            .is_err(),
        "a refused check must not write a frame"
    );
}

#[tokio::test]
async fn a_refused_check_writes_nothing_and_does_not_make_the_channel_uncertain() {
    let (mux, mut peer) = pair();
    let conn = attached(&mux, &mut peer, "chat-a").await;
    let err = conn
        .request_checked("turn/start", json!({"sessionId":"chat-a"}), refusing())
        .await
        .expect_err("the check refused");
    assert!(matches!(err, RpcError::Local { .. }), "{err:?}");
    no_frame(&mut peer).await;
    let (pending, uncertain, _) = conn.shared.close_state();
    assert_eq!(pending, 0, "the refused request is no longer registered");
    assert!(!uncertain, "nothing was sent, so nothing can run unseen");
    let close = tokio::spawn(async move { conn.close_input().await });
    let read = peer.next().await;
    assert_eq!(read["message"]["method"], "session/read");
    peer.reply(
        &read,
        json!({"state":{"session":{"id":"chat-a","status":{"type":"idle"}}}}),
    )
    .await;
    assert_eq!(peer.next().await["message"], Value::Null);
    close.await.unwrap();
    assert!(
        mux.death().is_none(),
        "the refusal must not abort the process"
    );
}

#[tokio::test]
async fn a_check_that_never_commits_is_not_uncertain_either() {
    let (mux, mut peer) = pair();
    let conn = attached(&mux, &mut peer, "chat-a").await;
    let ignoring: CommitCheck<'static> = Box::new(|_commit: &mut dyn FnMut()| Ok(()));
    let err = conn
        .request_checked("turn/start", json!({"sessionId":"chat-a"}), ignoring)
        .await
        .expect_err("a request that was not committed is an error");
    assert!(matches!(err, RpcError::Local { .. }), "{err:?}");
    no_frame(&mut peer).await;
    let (pending, uncertain, _) = conn.shared.close_state();
    assert_eq!((pending, uncertain), (0, false));
}

#[tokio::test]
async fn a_checked_request_runs_its_check_after_the_in_flight_permit_and_before_its_frame() {
    let (mux, mut peer) = pair_with_config(ConnectionConfig {
        interrupt_before_close: true,
        channel_max_in_flight: 1,
        ..ConnectionConfig::default()
    });
    let conn = attached(&mux, &mut peer, "chat-a").await;
    let first = tokio::spawn({
        let conn = conn.clone();
        async move {
            conn.request("session/read", json!({"sessionId":"chat-a"}))
                .await
        }
    });
    let first_frame = peer.next().await;
    // The only in-flight slot is taken: the check must not run yet.
    let ran = Arc::new(AtomicBool::new(false));
    let second = tokio::spawn({
        let (conn, ran) = (conn.clone(), ran.clone());
        async move {
            let check: CommitCheck<'static> = Box::new(move |commit: &mut dyn FnMut()| {
                ran.store(true, Ordering::SeqCst);
                commit();
                Ok(())
            });
            conn.request_checked("turn/start", json!({"sessionId":"chat-a"}), check)
                .await
        }
    });
    no_frame(&mut peer).await;
    assert!(
        !ran.load(Ordering::SeqCst),
        "check ran before it had a permit"
    );
    peer.reply(&first_frame, json!({"state":{}})).await;
    first.await.unwrap().unwrap();
    // The check ran under the permit, and only its commit put the frame on the wire.
    let frame = peer.next().await;
    assert_eq!(frame["message"]["method"], "turn/start");
    assert!(ran.load(Ordering::SeqCst));
    peer.reply(&frame, json!({"turn":{"id":"t1"}})).await;
    second.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_check_that_commits_and_then_errors_still_counts_as_sent() {
    let (mux, mut peer) = pair();
    let conn = attached(&mux, &mut peer, "chat-a").await;
    let sloppy: CommitCheck<'static> = Box::new(|commit: &mut dyn FnMut()| {
        commit();
        Err(RpcError::Local {
            method: "turn/start".to_owned(),
            source: Box::new(std::io::Error::other("late refusal")),
        })
    });
    let err = conn
        .request_checked("turn/start", json!({"sessionId":"chat-a"}), sloppy)
        .await
        .expect_err("the check returned an error");
    assert!(matches!(err, RpcError::Local { .. }), "{err:?}");
    assert_eq!(peer.next().await["message"]["method"], "turn/start");
    let (_, uncertain, _) = conn.shared.close_state();
    assert!(
        uncertain,
        "the frame was written, so Vibe may run it unseen"
    );
}
