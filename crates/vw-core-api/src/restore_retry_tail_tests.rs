//! Ordered Retry and Cancel overlaps after the native resume reply.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::unwrap_used)]
async fn cancel_after_resume_success_does_not_claim_a_completed_retry() {
    let serial = crate::stuck::tail_test_seam::serial().await;
    let rig = Rig::new("retry-success-cancel-tail").await;
    rig.release();
    rig.core.note_stuck("chat");
    let (reached, release) = crate::stuck::tail_test_seam::arm_completed(
        &serial,
        Arc::as_ptr(&rig.core) as usize,
        "chat",
    );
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
    tokio::time::timeout(WAIT_FOR_EVENT, reached)
        .await
        .expect("resume must reach its completed success tail")
        .unwrap();
    let CommandResult::Reply { result: cancel, .. } = rig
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
    let core = rig.core.clone();
    let mut second = tokio::spawn(async move {
        core.execute(
            Origin::Ui,
            Command::RetryReopen {
                session_id: "chat".to_owned(),
            },
        )
        .await
    });
    let second_early = tokio::time::timeout(Duration::from_secs(2), &mut second).await;
    let answered_early = second_early.is_ok();
    release.send(()).unwrap();
    let CommandResult::Reply { result: reopen, .. } = tokio::time::timeout(WAIT_FOR_EVENT, retry)
        .await
        .unwrap()
        .unwrap()
        .unwrap()
    else {
        panic!("RetryReopen must answer with a reply")
    };
    let second_result = match second_early {
        Ok(joined) => joined.unwrap().unwrap(),
        Err(_) => tokio::time::timeout(WAIT_FOR_EVENT, second)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
    };
    let CommandResult::Reply {
        result: second_reply,
        ..
    } = second_result
    else {
        panic!("second RetryReopen must answer with a reply")
    };
    let sends = rig.resume_calls("chat");
    println!(
        "completed resume overlap: cancel={cancel} retry={reopen} second={second_reply} second_early={answered_early} sends={sends}"
    );
    rig.finish().await;
    assert_eq!(cancel["cancelled"], false);
    assert_eq!(reopen["reopened"], true);
    assert_eq!(second_reply["reopened"], true);
    assert!(
        !answered_early,
        "coalesced retry must wait for the first final result"
    );
    assert_eq!(sends, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::unwrap_used)]
async fn cancel_after_native_resume_reply_preserves_recovery() {
    let serial = crate::stuck::tail_test_seam::serial().await;
    let rig = Rig::new("retry-native-reply-cancel-tail").await;
    rig.release();
    rig.core.note_stuck("chat");
    let (reached, release) =
        crate::stuck::tail_test_seam::arm_native(&serial, Arc::as_ptr(&rig.core) as usize, "chat");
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
    tokio::time::timeout(WAIT_FOR_EVENT, reached)
        .await
        .expect("native session/resume must answer")
        .unwrap();
    let CommandResult::Reply { result: cancel, .. } = rig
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
    release.send(()).unwrap();
    let outcome = tokio::time::timeout(WAIT_FOR_EVENT, retry)
        .await
        .unwrap()
        .unwrap();
    let sends = rig.resume_calls("chat");
    println!("native resume overlap: cancel={cancel} retry={outcome:?} sends={sends}");
    rig.finish().await;
    assert_eq!(cancel["cancelled"], false);
    let CommandResult::Reply { result: reopen, .. } = outcome.unwrap() else {
        panic!("RetryReopen must answer with a reply")
    };
    assert_eq!(reopen["reopened"], true);
    assert_eq!(sends, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::unwrap_used)]
async fn coalesced_retry_waits_for_failed_post_resume_work() {
    let serial = crate::stuck::tail_test_seam::serial().await;
    let rig = Rig::new("retry-native-postwork-error").await;
    rig.release();
    rig.core.note_stuck("chat");
    let (reached, release) = crate::stuck::tail_test_seam::arm_native_failure(
        &serial,
        Arc::as_ptr(&rig.core) as usize,
        "chat",
    );
    let core = rig.core.clone();
    let first = tokio::spawn(async move {
        core.execute(
            Origin::Ui,
            Command::RetryReopen {
                session_id: "chat".to_owned(),
            },
        )
        .await
    });
    tokio::time::timeout(WAIT_FOR_EVENT, reached)
        .await
        .expect("native session/resume must answer")
        .unwrap();
    let CommandResult::Reply { result: cancel, .. } = rig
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
    let core = rig.core.clone();
    let mut second = tokio::spawn(async move {
        core.execute(
            Origin::Ui,
            Command::RetryReopen {
                session_id: "chat".to_owned(),
            },
        )
        .await
    });
    let early = tokio::time::timeout(Duration::from_millis(300), &mut second).await;
    let answered_early = early.is_ok();
    release.send(()).unwrap();
    let first_result = tokio::time::timeout(WAIT_FOR_EVENT, first)
        .await
        .unwrap()
        .unwrap();
    let second_result = match early {
        Ok(joined) => joined.unwrap(),
        Err(_) => tokio::time::timeout(WAIT_FOR_EVENT, second)
            .await
            .unwrap()
            .unwrap(),
    };
    let sends = rig.resume_calls("chat");
    println!(
        "failed post-resume overlap: cancel={cancel} first={first_result:?} second={second_result:?} second_early={answered_early} sends={sends}"
    );
    rig.finish().await;
    assert_eq!(cancel["cancelled"], false);
    assert!(
        !answered_early,
        "coalesced retry must await post-resume work"
    );
    let first_error = first_result.unwrap_err();
    let second_error = second_result.unwrap_err();
    assert_eq!(first_error.code, ErrorCode::ServerUnavailable);
    assert_eq!(first_error.method.as_deref(), Some("plugin/reload"));
    assert_eq!(second_error, first_error);
    assert_eq!(sends, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::unwrap_used)]
async fn catalog_failure_after_resume_keeps_its_method() {
    let rig = Rig::new("retry-post-resume-catalog-error").await;
    rig.release();
    std::fs::write(rig.home.join("reject-catalog"), "").unwrap();
    rig.core.note_stuck("chat");
    let result = rig
        .core
        .execute(
            Origin::Ui,
            Command::RetryReopen {
                session_id: "chat".to_owned(),
            },
        )
        .await;
    let calls: Vec<String> = std::fs::read_to_string(rig.home.join("calls"))
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|call| call["method"].as_str().map(str::to_owned))
        .collect();
    let resume = calls
        .iter()
        .rposition(|method| method == "session/resume")
        .expect("retry must send session/resume");
    let catalog = calls
        .iter()
        .rposition(|method| method == "plugin_catalog/read")
        .expect("post-resume recovery must read the plugin catalog");
    let sends = rig.resume_calls("chat");
    println!("post-resume catalog result={result:?} sends={sends} calls={calls:?}");
    rig.finish().await;
    assert!(
        catalog > resume,
        "catalog failure must follow native resume"
    );
    assert_eq!(sends, 1);
    let error = result.unwrap_err();
    assert_eq!(error.code, ErrorCode::ServerError);
    assert_eq!(error.method.as_deref(), Some("plugin_catalog/read"));
}
