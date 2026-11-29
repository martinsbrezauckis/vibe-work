//! Late server callback and queue-return work must wait at the controlled restart hold.
//! The tests poll the actual workers while a ready server is held; no timer proves the edge.
use super::*;
use std::future::Future;
use std::task::{Context, Poll, Waker};

fn open_callback(core: &crate::Core, id: &str) {
    core.shared
        .gate
        .register_callback(&json!({"callback": {
            "id":id,"callbackId":id,"sessionId":"late-chat","type":"callback",
            "detail":{"kind":"approval","effect":{"toolName":"file_system.write_file"},
                "requiredPermissions":[],"choices":["approve","deny"]},
            "state":{"status":"open"}
        }}))
        .unwrap();
}

#[tokio::test]
async fn late_automatic_and_transport_answers_do_not_claim_old_server_cards() {
    let (api, _root, _work, _keys, core) =
        super::restartrace_round2_tests::fixture("late-callbacks").await;
    open_callback(&core, "automatic");
    open_callback(&core, "transport-yes");
    open_callback(&core, "transport-no");
    let hold = core.shared.supervisor.hold_restart().await.unwrap();
    let mut automatic = Box::pin(crate::pump::callbacks::carry_answer(
        core.shared.clone(),
        "late-chat".into(),
        "automatic".into(),
        crate::pump::callbacks::Carried::OwnSkillRead,
        crate::stops::generation(&core.shared, "late-chat"),
    ));
    let mut yes = Box::pin(crate::ask::tool_calls::answer_transport(
        core.shared.clone(),
        "late-chat".into(),
        "transport-yes".into(),
        json!({"type":"approval","decision":{"type":"approve"}}),
    ));
    let mut no = Box::pin(crate::ask::tool_calls::answer_transport(
        core.shared.clone(),
        "late-chat".into(),
        "transport-no".into(),
        json!({"type":"approval","decision":{"type":"deny"}}),
    ));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(automatic.as_mut().poll(&mut cx), Poll::Pending));
    assert!(matches!(yes.as_mut().poll(&mut cx), Poll::Pending));
    assert!(matches!(no.as_mut().poll(&mut cx), Poll::Pending));
    assert_eq!(
        core.shared.gate.open_callbacks().len(),
        3,
        "no late worker may claim a card on the held server"
    );
    drop(hold);
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(automatic, yes, no);
    })
    .await
    .unwrap();
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn late_queue_return_does_not_begin_removal_during_the_hold() {
    let (api, _root, _work, _keys, core) =
        super::restartrace_round2_tests::fixture("late-queue-return").await;
    let hold = core.shared.supervisor.hold_restart().await.unwrap();
    crate::queue_return::observe(
        &core.shared,
        &vw_session::Change::QueueReplaced {
            session_id: "late-chat".into(),
            queue: json!({"paused":true,"items":[{"id":"queued","content":"still queued"}]}),
        },
    );
    assert!(
        !crate::queue_return::running(&core.shared, "late-chat"),
        "queue removal must wait until admission reopens"
    );
    drop(hold);
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn late_stop_cancellation_does_not_claim_an_old_server_card() {
    let (api, _root, _work, _keys, core) =
        super::restartrace_round2_tests::fixture("late-stop-card").await;
    open_callback(&core, "late-stop");
    let hold = core.shared.supervisor.hold_restart().await.unwrap();
    let mut cancelling = Box::pin(crate::stop_tree::cancel_late_cards(
        core.shared.clone(),
        "late-chat".into(),
    ));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(cancelling.as_mut().poll(&mut cx), Poll::Pending));
    assert_eq!(
        core.shared.gate.open_callbacks().len(),
        1,
        "late Stop cancellation must wait until admission reopens"
    );
    drop(hold);
    tokio::time::timeout(Duration::from_secs(5), cancelling)
        .await
        .unwrap();
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn merged_debug_retry_waits_for_admission_then_reaches_server() {
    let (api, _root, _work, _keys, core) =
        super::restartrace_round2_tests::fixture("merged-retry-origin").await;
    let hold = core.shared.supervisor.hold_restart().await.unwrap();
    let mut retry = Box::pin(core.execute(
        crate::Origin::DebugApi,
        crate::Command::Call {
            method: "turn/retry".into(),
            params: json!({"sessionId":"late-chat"}),
            confirmation_token: None,
        },
    ));
    assert!(matches!(
        retry.as_mut().poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    ));
    drop(hold);
    let backend_error = tokio::time::timeout(Duration::from_secs(5), retry)
        .await
        .unwrap()
        .expect_err("retry reaches the server after admission");
    assert_eq!(backend_error.code, crate::ErrorCode::ServerError);
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn merged_ui_retry_checks_admission_before_plugin_prework_lock() {
    let (api, _root, _work, _keys, core) =
        super::restartrace_round2_tests::fixture("merged-retry-lock").await;
    let hold = core.shared.supervisor.hold_restart().await.unwrap();
    let mut retry = Box::pin(core.execute(
        crate::Origin::Ui,
        crate::Command::Call {
            method: "turn/retry".into(),
            params: json!({"sessionId":"late-chat"}),
            confirmation_token: None,
        },
    ));
    assert!(matches!(
        retry.as_mut().poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    ));
    let prework = tokio::time::timeout(
        Duration::from_secs(1),
        core.shared.plugin_refresh.lock("late-chat"),
    )
    .await
    .expect("pre-work lock stays free while retry waits for admission");
    drop(prework);
    drop(hold);
    let _ = tokio::time::timeout(Duration::from_secs(5), retry)
        .await
        .unwrap();
    core.shutdown().await;
    api.task.abort();
}
