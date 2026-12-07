//! The tab-move person pause on helper browsers: reason, held call reply, resume and per-chat isolation. Split from
//! `frames_tests.rs` (size limit); the fixtures come from that parent module.
use super::tests::{fixture, frames, rows, turn};
use crate::chrome_control::{gateway, owner};
use crate::paused_tools::{BROWSER, CHROME_RESUMED_NOTE};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn tab_moved_person_pause_sets_reason_and_held_call_reply() {
    let (core, seen) = fixture("frame-tab-moved-reply").await;
    let owner = Arc::downgrade(&core.shared);
    owner::observe(
        &owner,
        &json!({
            "method":"notifications/owner/frameControl",
            "params":{
                "sessionId":"task-a",
                "clientSessionId":"a",
                "profileId":"chrome:p",
                "state":"active",
                "personPause":{"state":"paused","seq":1,"reason":"tab_moved"}
            }
        }),
    )
    .unwrap();
    assert!(core.shared.paused_tools.is_paused("a", BROWSER));
    let view = serde_json::to_value(core.shared.paused_tools.view("a")).unwrap();
    assert_eq!(view["paused"][0]["reason"], "tab_moved");

    tokio::time::pause();
    let reply = gateway::call(
        &core.shared,
        "a",
        "chrome_execute",
        json!({"sessionId":"task-a","action":"page.read","args":{}}),
    )
    .await;
    tokio::time::resume();

    assert_eq!(reply, Err(crate::paused_tools::TAB_MOVED.to_owned()));
    assert!(
        !seen
            .lock()
            .unwrap()
            .iter()
            .any(|(tool, _)| tool == "chrome_execute"),
        "nothing reached the helper while paused"
    );
    core.shutdown().await;
}

#[tokio::test]
async fn person_pause_without_reason_or_other_reason_keeps_todays_held_call_reply() {
    for (suffix, pause) in [
        ("missing", json!({"state":"paused","seq":1})),
        (
            "other",
            json!({"state":"paused","seq":1,"reason":"user_clicked"}),
        ),
    ] {
        let (core, _) = fixture(&format!("frame-pause-reason-{suffix}")).await;
        rows(
            &core,
            &json!([{"sessionId":"task-a","state":"active","personPause":pause}]),
        );
        assert!(core.shared.paused_tools.is_paused("a", BROWSER));
        tokio::time::pause();
        let reply = gateway::call(
            &core.shared,
            "a",
            "chrome_execute",
            json!({"sessionId":"task-a","action":"page.read","args":{}}),
        )
        .await;
        tokio::time::resume();
        assert_eq!(
            reply,
            Err(crate::paused_tools::TIMED_OUT.to_owned()),
            "{suffix}"
        );
        core.shutdown().await;
    }
}

#[tokio::test]
async fn tab_moved_pause_holds_call_until_resume_then_runs() {
    let (core, seen) = fixture("frame-tab-moved-resume").await;
    let owner = Arc::downgrade(&core.shared);
    owner::observe(
        &owner,
        &json!({
            "method":"notifications/owner/frameControl",
            "params":{
                "sessionId":"task-a",
                "clientSessionId":"a",
                "profileId":"chrome:p",
                "state":"active",
                "personPause":{"state":"paused","seq":1,"reason":"tab_moved"}
            }
        }),
    )
    .unwrap();
    let call = tokio::spawn({
        let shared = core.shared.clone();
        async move {
            gateway::call(
                &shared,
                "a",
                "chrome_execute",
                json!({"sessionId":"task-a","action":"page.read","args":{}}),
            )
            .await
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!call.is_finished(), "held while tab_moved paused");
    owner::observe(
        &owner,
        &json!({
            "method":"notifications/owner/frameControl",
            "params":{
                "sessionId":"task-a",
                "clientSessionId":"a",
                "profileId":"chrome:p",
                "state":"active",
                "personPause":{"state":"resumed","seq":2}
            }
        }),
    )
    .unwrap();
    let answer = call.await.unwrap().expect("runs after Resume");
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|(tool, _)| tool == "chrome_execute")
    );
    assert_eq!(
        answer["vwMcpResult"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default(),
        CHROME_RESUMED_NOTE
    );
    core.shutdown().await;
}

#[tokio::test]
async fn tab_moved_reason_stays_isolated_per_chat_and_updates_existing_pause() {
    let (core, _) = fixture("frame-tab-moved-two-chats").await;
    turn(&core, "b", "two", true);
    core.shared.chrome_control.work.lock().unwrap().open(
        "task-b",
        "b",
        "active",
        "edge:q",
        Some("two"),
    );
    core.shared
        .chrome_control
        .tasks
        .lock()
        .unwrap()
        .insert("task-b".into(), "b".into());
    rows(
        &core,
        &json!([
            {"sessionId":"task-a","state":"active","personPause":{"state":"paused","seq":1}},
            {"sessionId":"task-b","state":"active","personPause":{"state":"paused","seq":1}}
        ]),
    );
    assert_eq!(core.shared.paused_tools.view("a").paused[0].reason, None);
    assert_eq!(core.shared.paused_tools.view("b").paused[0].reason, None);

    rows(
        &core,
        &json!([
            {"sessionId":"task-a","state":"active","personPause":{"state":"paused","seq":2,"reason":"tab_moved"}},
            {"sessionId":"task-b","state":"active","personPause":{"state":"paused","seq":1}}
        ]),
    );
    assert_eq!(
        core.shared.paused_tools.view("a").paused[0]
            .reason
            .as_deref(),
        Some("tab_moved")
    );
    assert_eq!(core.shared.paused_tools.view("b").paused[0].reason, None);

    tokio::time::pause();
    let reply_a = gateway::call(
        &core.shared,
        "a",
        "chrome_execute",
        json!({"sessionId":"task-a","action":"page.read","args":{}}),
    )
    .await;
    let reply_b = gateway::call(
        &core.shared,
        "b",
        "chrome_execute",
        json!({"sessionId":"task-b","action":"page.read","args":{}}),
    )
    .await;
    tokio::time::resume();

    assert_eq!(reply_a, Err(crate::paused_tools::TAB_MOVED.to_owned()));
    assert_eq!(reply_b, Err(crate::paused_tools::TIMED_OUT.to_owned()));
    core.shutdown().await;
}

fn idle_tab_moved_row(seq: u64) -> Value {
    json!({
        "method":"notifications/owner/frameControl",
        "params":{
            "sessionId":"task-a","clientSessionId":"a","profileId":"chrome:p","state":"active",
            "personPause":{"state":"paused","seq":seq,"reason":"tab_moved"}
        }
    })
}

/// A person's move pauses the helper session whether or not a turn runs. Between turns the chat shows the paused
/// line with Resume, the next turn's browser call answers the moved-tab text (not the generic frame error), and
/// Resume while idle sends the helper the acknowledged `working` frame that ends its pause.
#[tokio::test]
async fn tab_moved_pause_between_turns_shows_line_answers_paused_text_and_resumes() {
    let (core, seen) = fixture("frame-tab-moved-idle").await;
    turn(&core, "a", "one", false);
    let owner = Arc::downgrade(&core.shared);
    owner::observe(&owner, &idle_tab_moved_row(1)).unwrap();
    assert!(core.shared.paused_tools.is_paused("a", BROWSER));
    let view = serde_json::to_value(core.shared.paused_tools.view("a")).unwrap();
    assert_eq!(view["paused"][0]["reason"], "tab_moved");
    let sent = frames(&seen).await;
    let last = sent.last().expect("a paused frame is acknowledged");
    assert_eq!(
        (last["state"].as_str(), last["ackPause"].as_u64()),
        (Some("paused"), Some(1))
    );

    // A late event of the finished turn must not clear the helper's pause.
    crate::paused_tools_commands::turn_finished(&core.shared, "a");
    assert!(core.shared.paused_tools.is_paused("a", BROWSER));

    // The next turn's call is held, then answers the moved-tab text.
    turn(&core, "a", "two", true);
    tokio::time::pause();
    let reply = gateway::call(
        &core.shared,
        "a",
        "chrome_execute",
        json!({"sessionId":"task-a","action":"page.read","args":{}}),
    )
    .await;
    tokio::time::resume();
    assert_eq!(reply, Err(crate::paused_tools::TAB_MOVED.to_owned()));
    turn(&core, "a", "two", false);

    // Resume while idle: the helper gets `working` with the acknowledged sequence.
    core.shared.paused_tools.resume("a", None);
    super::sync_chat(&core.shared, "a");
    let sent = frames(&seen).await;
    let last = sent.last().unwrap();
    assert_eq!(
        (last["state"].as_str(), last["ackPause"].as_u64()),
        (Some("working"), Some(1)),
        "{sent:?}"
    );
    core.shutdown().await;
}

/// A second tab move into the same chat after the first one was resumed: the app pauses and resumes again with the
/// helper's new sequence, and the next browser call is not refused with the generic frame error.
#[tokio::test]
async fn second_tab_move_into_the_same_chat_pauses_and_resumes_with_the_new_sequence() {
    let (core, seen) = fixture("frame-tab-moved-twice").await;
    let owner = Arc::downgrade(&core.shared);
    for seq in [1u64, 2] {
        turn(&core, "a", "one", true);
        owner::observe(&owner, &idle_tab_moved_row(seq)).unwrap();
        assert!(
            core.shared.paused_tools.is_paused("a", BROWSER),
            "pause {seq}"
        );
        let sent = frames(&seen).await;
        let last = sent.last().unwrap();
        assert_eq!(
            (last["state"].as_str(), last["ackPause"].as_u64()),
            (Some("paused"), Some(seq)),
            "{sent:?}"
        );
        core.shared.paused_tools.resume("a", None);
        super::sync_chat(&core.shared, "a");
        let sent = frames(&seen).await;
        let last = sent.last().unwrap();
        assert_eq!(
            (last["state"].as_str(), last["ackPause"].as_u64()),
            (Some("working"), Some(seq)),
            "{sent:?}"
        );
        turn(&core, "a", "one", false);
    }
    core.shutdown().await;
}

/// The helper ends a tab-move pause only on a `working` frame carrying the acknowledged sequence, so the app must keep
/// that pause and its acknowledgement when the turn ends (session `releasing`, then `idle`) and still deliver the
/// `working` frame on Resume. Two moves in a row, each ended by a turn end, then a browser call.
#[tokio::test]
async fn tab_move_pause_and_ack_survive_turn_end_releasing_and_idle_for_two_moves() {
    let (core, seen) = fixture("frame-tab-moved-end-turn").await;
    let owner = Arc::downgrade(&core.shared);
    for seq in [1u64, 2] {
        turn(&core, "a", "one", true);
        rows(&core, &json!([{"sessionId":"task-a","state":"active"}]));
        owner::observe(&owner, &idle_tab_moved_row(seq)).unwrap();
        let paused_at = frames(&seen).await.len();
        assert!(
            core.shared.paused_tools.is_paused("a", BROWSER),
            "pause {seq}"
        );

        // The turn ends before the person presses Resume: the session goes releasing, then idle.
        turn(&core, "a", "one", false);
        super::super::end_turn(&core.shared, "a");
        let state = |core: &crate::Core| {
            core.shared.chrome_control.work.lock().unwrap().sessions()[0]
                .2
                .clone()
        };
        assert_eq!(state(&core), "releasing");
        rows(&core, &json!([{"sessionId":"task-a","state":"idle"}]));
        super::sync_chat(&core.shared, "a");
        let sent = frames(&seen).await;
        assert!(
            sent[paused_at - 1..]
                .iter()
                .all(|frame| frame["state"] != "off"),
            "an off frame would erase the acknowledged pause: {sent:?}"
        );
        assert!(
            core.shared.paused_tools.is_paused("a", BROWSER),
            "pause kept {seq}"
        );

        // Resume while the session is idle: the helper still gets `working` with the acknowledged sequence.
        core.shared.paused_tools.resume("a", None);
        super::sync_chat(&core.shared, "a");
        let sent = frames(&seen).await;
        let last = sent.last().unwrap();
        assert_eq!(
            (last["state"].as_str(), last["ackPause"].as_u64()),
            (Some("working"), Some(seq)),
            "{sent:?}"
        );
        // The helper confirms its pause ended.
        owner::observe(
            &owner,
            &json!({"method":"notifications/owner/frameControl","params":{
                "sessionId":"task-a","clientSessionId":"a","profileId":"chrome:p","state":"idle",
                "personPause":{"state":"resumed","seq":seq}}}),
        )
        .unwrap();
    }
    turn(&core, "a", "two", true);
    rows(&core, &json!([{"sessionId":"task-a","state":"active"}]));
    let reply = gateway::call(
        &core.shared,
        "a",
        "chrome_execute",
        json!({"sessionId":"task-a","action":"page.read","args":{}}),
    )
    .await;
    assert!(reply.is_ok(), "{reply:?}");
    core.shutdown().await;
}

/// The installed Linux run (T3): turn 1 ends with a move resumed and settled (`moved` cleared, session idle); turn 2
/// starts without a browser tool, so the session stays idle when the second move arrives. The pause must be
/// acknowledged with a `paused` frame (not `off`), or the later `working` frame is refused by the helper.
#[tokio::test]
async fn second_move_into_an_idle_session_at_the_start_of_the_next_turn_is_acknowledged_and_resumes()
 {
    let (core, seen) = fixture("frame-tab-moved-idle-second").await;
    let owner = Arc::downgrade(&core.shared);
    let state = |core: &crate::Core| {
        core.shared.chrome_control.work.lock().unwrap().sessions()[0]
            .2
            .clone()
    };
    // Turn 1: move 1, Resume, the helper confirms, the turn ends and the session settles idle.
    turn(&core, "a", "one", true);
    rows(&core, &json!([{"sessionId":"task-a","state":"active"}]));
    owner::observe(&owner, &idle_tab_moved_row(1)).unwrap();
    core.shared.paused_tools.resume("a", None);
    super::sync_chat(&core.shared, "a");
    owner::observe(
        &owner,
        &json!({"method":"notifications/owner/frameControl","params":{
            "sessionId":"task-a","clientSessionId":"a","profileId":"chrome:p","state":"active",
            "personPause":{"state":"resumed","seq":1}}}),
    )
    .unwrap();
    turn(&core, "a", "one", false);
    super::super::end_turn(&core.shared, "a");
    rows(&core, &json!([{"sessionId":"task-a","state":"idle"}]));
    super::sync_chat(&core.shared, "a");
    assert_eq!(state(&core), "idle");
    assert!(
        !core
            .shared
            .chrome_control
            .frames
            .lock()
            .unwrap()
            .moved
            .contains("task-a"),
        "the first move settled: nothing is marked moved any more"
    );

    // Turn 2 starts without a browser tool; the second move arrives while the session is idle.
    turn(&core, "a", "two", true);
    let before = frames(&seen).await.len();
    owner::observe(
        &owner,
        &json!({"method":"notifications/owner/frameControl","params":{
            "sessionId":"task-a","clientSessionId":"a","profileId":"chrome:p","state":"idle",
            "personPause":{"state":"paused","seq":2,"reason":"tab_moved"}}}),
    )
    .unwrap();
    assert!(core.shared.paused_tools.is_paused("a", BROWSER));
    let sent = frames(&seen).await;
    let last = sent[before..]
        .last()
        .expect("a frame acknowledges the second move");
    assert_eq!(
        (last["state"].as_str(), last["ackPause"].as_u64()),
        (Some("paused"), Some(2)),
        "the helper accepts only a paused frame as the acknowledgement: {sent:?}"
    );

    // Resume: the helper gets `working` with the same sequence.
    core.shared.paused_tools.resume("a", None);
    super::sync_chat(&core.shared, "a");
    let sent = frames(&seen).await;
    let last = sent.last().unwrap();
    assert_eq!(
        (last["state"].as_str(), last["ackPause"].as_u64()),
        (Some("working"), Some(2)),
        "{sent:?}"
    );
    core.shutdown().await;
}

/// A tab-move pause survives a turn's end and ends only with Resume or Stop. Deleting the chat did neither: its entry
/// stayed in `paused_tools` and its view was published again with every later pause change (seen on macOS before
/// 0.1.25).
#[tokio::test]
async fn deleting_a_chat_ends_its_tab_move_pause_and_leaves_other_chats_paused() {
    let (core, _) = fixture("frame-tab-moved-delete").await;
    turn(&core, "b", "two", true);
    core.shared.chrome_control.work.lock().unwrap().open(
        "task-b",
        "b",
        "active",
        "chrome:p",
        Some("two"),
    );
    core.shared
        .chrome_control
        .tasks
        .lock()
        .unwrap()
        .insert("task-b".into(), "b".into());
    let pause = json!({"state":"paused","seq":1,"reason":"tab_moved"});
    rows(
        &core,
        &json!([
            {"sessionId":"task-a","state":"active","personPause":pause},
            {"sessionId":"task-b","state":"active","personPause":pause},
        ]),
    );
    assert!(core.shared.paused_tools.is_paused("a", BROWSER));
    assert!(core.shared.paused_tools.is_paused("b", BROWSER));

    crate::chrome_control::end_chat(&core.shared, "a", true);

    assert!(!core.shared.paused_tools.is_paused("a", BROWSER));
    let view = serde_json::to_value(core.shared.paused_tools.view("a")).unwrap();
    assert_eq!(view["paused"], json!([]), "{view}");
    assert_eq!(
        core.shared.paused_tools.chats(),
        vec!["b".to_owned()],
        "only the other chat is still published"
    );
    core.shutdown().await;
}
