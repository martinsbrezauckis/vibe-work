//! Cancelling a restore retry at each wait of its boundary, and a cancel racing the holder read or an uncertain reload,
//! over the same deterministic stdio mux peer as the other restore cancel tests.
//! Uses the shared rig of `restore_cancel_tests.rs`; no browser, model or provider login is used.

use std::time::Duration;

use super::cancel_tests::{Rig, WAIT_FOR_EVENT};
use crate::{Command, CommandResult, Core, ErrorCode, Origin};

#[allow(clippy::unwrap_used)]
async fn wait_for_restart(core: &Core) {
    let mut states = core.shared.supervisor.state();
    tokio::time::timeout(WAIT_FOR_EVENT, async {
        loop {
            if matches!(
                &*states.borrow_and_update(),
                vw_supervisor::SupervisorState::Restarting { .. }
            ) {
                return;
            }
            states.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
}

#[allow(clippy::unwrap_used)]
async fn wait_for_ready_after_restart(core: &Core) {
    let mut states = core.shared.supervisor.state();
    tokio::time::timeout(WAIT_FOR_EVENT, async {
        loop {
            if matches!(
                &*states.borrow_and_update(),
                vw_supervisor::SupervisorState::Ready { generation: 2, .. }
            ) {
                return;
            }
            states.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
}

#[allow(clippy::unwrap_used)]
async fn cancel_retry_during_server_wait(second_wait: bool) {
    let name = if second_wait {
        "retry-second-server-wait"
    } else {
        "retry-first-server-wait"
    };
    let id = if second_wait {
        "second-wait-chat"
    } else {
        "chat"
    };
    let rig = Rig::new_with_backoff(name, Some(Duration::from_secs(3))).await;
    rig.release();
    rig.core.note_stuck(id);
    let before = rig.resume_calls(id);
    if second_wait {
        crate::dispatch::retry_wait_test_seam::arm(id);
    } else {
        assert!(rig.core.shared.supervisor.kill_now());
        wait_for_restart(&rig.core).await;
    }
    let core = rig.core.clone();
    let waiting = tokio::spawn(async move {
        core.execute(
            Origin::Ui,
            Command::RetryReopen {
                session_id: id.to_owned(),
            },
        )
        .await
    });
    if second_wait {
        wait_for_restart(&rig.core).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !waiting.is_finished(),
        "retry must be held before the server is ready"
    );
    let CommandResult::Reply { result, .. } = rig
        .core
        .execute(
            Origin::Ui,
            Command::CancelReopen {
                session_id: id.to_owned(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("CancelReopen must answer with a reply")
    };
    let cancelled = result["cancelled"] == true;
    let outcome = tokio::time::timeout(WAIT_FOR_EVENT, waiting)
        .await
        .unwrap()
        .unwrap();
    wait_for_ready_after_restart(&rig.core).await;
    let sent = rig.resume_calls(id) - before;
    println!(
        "retry wait phase={name} cancelled={cancelled} outcome={outcome:?} session/resume sends={sent}"
    );
    rig.finish().await;
    assert!(cancelled, "Stop trying must acknowledge the waiting retry");
    assert_eq!(outcome.unwrap_err().code, ErrorCode::Cancelled);
    assert_eq!(sent, 0, "the cancelled retry must not resume after Ready");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_retry_during_first_server_wait_prevents_late_resume() {
    cancel_retry_during_server_wait(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_retry_during_second_server_wait_prevents_late_resume() {
    cancel_retry_during_server_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::unwrap_used)]
async fn cancel_retry_during_post_resume_work_keeps_the_channel() {
    let rig = Rig::new("retry-cancel-during-open").await;
    rig.core.note_stuck("chat");
    let core = rig.core.clone();
    let retry = tokio::spawn(async move {
        core.execute(
            Origin::Ui,
            Command::RetryReopen {
                session_id: "chat".to_owned(),
            },
        )
        .await
    });
    rig.reached("approval-held").await;
    assert_eq!(rig.resume_calls("chat"), 1);
    let CommandResult::Reply { result, .. } = rig
        .core
        .execute(
            Origin::Ui,
            Command::CancelReopen {
                session_id: "chat".to_owned(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("CancelReopen must answer with a reply")
    };
    // Native session/resume already answered; post-resume work is still held.
    assert_eq!(result["cancelled"], false);
    assert!(!retry.is_finished(), "post-resume work is still held");
    rig.release();
    let CommandResult::Reply {
        result: reopened, ..
    } = retry.await.unwrap().unwrap()
    else {
        panic!("RetryReopen must answer with a reply")
    };
    assert_eq!(reopened["reopened"], true);
    assert!(!rig.core.shared.stuck.is_stuck("chat"));
    assert!(rig.core.shared.channels.has_channel("chat"));
    let CommandResult::Reply { result, .. } = rig
        .core
        .execute(
            Origin::Ui,
            Command::CancelReopen {
                session_id: "chat".to_owned(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("CancelReopen must answer with a reply")
    };
    assert_eq!(result["cancelled"], false);
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::unwrap_used)]
async fn completed_retry_keeps_success_after_a_late_cancel() {
    let rig = Rig::new("retry-completed-before-cancel").await;
    rig.release();
    rig.core.note_stuck("chat");
    let CommandResult::Reply { result, .. } = rig
        .core
        .execute(
            Origin::Ui,
            Command::RetryReopen {
                session_id: "chat".to_owned(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("RetryReopen must answer with a reply")
    };
    assert_eq!(result["reopened"], true);
    assert_eq!(rig.resume_calls("chat"), 1);
    assert!(!rig.core.shared.stuck.is_stuck("chat"));
    let CommandResult::Reply { result, .. } = rig
        .core
        .execute(
            Origin::Ui,
            Command::CancelReopen {
                session_id: "chat".to_owned(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("CancelReopen must answer with a reply")
    };
    assert_eq!(result["cancelled"], false);
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::unwrap_used)]
async fn cancel_during_holder_read_sends_no_late_resume() {
    let rig = Rig::new_with_backoff("retry-cancel-holder-read", Some(Duration::from_secs(3))).await;
    rig.release();
    std::fs::write(rig.home.join("hold-lease"), "").unwrap();
    rig.core.note_stuck("chat");
    assert!(rig.core.shared.supervisor.kill_now());
    wait_for_restart(&rig.core).await;
    let core = rig.core.clone();
    let mut retry = tokio::spawn(async move {
        core.execute(
            Origin::Ui,
            Command::RetryReopen {
                session_id: "chat".to_owned(),
            },
        )
        .await
    });
    rig.reached("lease-held").await;
    let CommandResult::Reply { result, .. } = rig
        .core
        .execute(
            Origin::Ui,
            Command::CancelReopen {
                session_id: "chat".to_owned(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("CancelReopen must answer with a reply")
    };
    assert_eq!(result["cancelled"], true);
    let before_release = tokio::time::timeout(Duration::from_millis(500), &mut retry).await;
    let promptly_cancelled = before_release.is_ok();
    std::fs::write(rig.home.join("release-lease"), "").unwrap();
    let outcome = match before_release {
        Ok(result) => result.unwrap(),
        Err(_) => tokio::time::timeout(WAIT_FOR_EVENT, retry)
            .await
            .unwrap()
            .unwrap(),
    };
    let sends = rig.resume_calls("chat");
    println!("holder-read cancel outcome={outcome:?} session/resume sends={sends}");
    rig.finish().await;
    assert!(
        promptly_cancelled,
        "Stop trying must finish while the holder read remains pending"
    );
    assert_eq!(outcome.unwrap_err().code, ErrorCode::Cancelled);
    assert_eq!(sends, 0, "Stop trying before admission must prevent resume");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::unwrap_used)]
async fn uncertain_reload_after_resume_never_replays_retry_reopen() {
    let rig = Rig::new_with_backoff("retry-post-resume-replay", Some(Duration::from_secs(3))).await;
    rig.release();
    let id = "post-resume-replay-chat";
    rig.core.note_stuck(id);
    crate::plugin_refresh::barrier::arm_uncertain_after_resume(id);
    let result = rig
        .core
        .execute(
            Origin::Ui,
            Command::RetryReopen {
                session_id: id.to_owned(),
            },
        )
        .await;
    wait_for_ready_after_restart(&rig.core).await;
    let sends = rig.resume_calls(id);
    println!("post-resume uncertain reload result={result:?} session/resume sends={sends}");
    rig.finish().await;
    assert_eq!(sends, 1, "one person retry must send only one resume");
    let error = result.unwrap_err();
    assert_eq!(error.code, ErrorCode::ServerUnavailable);
    assert_eq!(error.method.as_deref(), Some("plugin/reload"));
}
