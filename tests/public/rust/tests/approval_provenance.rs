//! Approval callback ownership through the core and real Vibe with a scripted model.
//! PREDICT: only the callback's session can answer it; user approval and denial each pass once,
//! and the emitted answer keeps the origin that actually sent it.

mod common;

use common::core::{ScriptRig, real_core};
use serde_json::json;
use vw_core_api::{Command, CommandResult, CoreEvent, ErrorCode, Origin};

async fn session(rig: &ScriptRig, mode: &str) -> String {
    let folder = rig.dir.join(format!(
        "session-{}",
        rig.core.status().loaded_sessions.len()
    ));
    std::fs::create_dir_all(&folder).unwrap();
    rig.core.register_picked_folder(&folder).unwrap();
    let session_id = match rig
        .core
        .execute(
            Origin::Ui,
            Command::StartSession {
                agent_config: Some(
                    json!({"approvalPolicy":"accept-edits", "cwd":folder, "trustWorkspace":true}),
                ),
            },
        )
        .await
        .unwrap()
    {
        CommandResult::Session { snapshot, .. } => snapshot.session_id,
        other => panic!("{other:?}"),
    };
    // A direct window-menu choice uses the same trusted switch as the app.
    rig.core
        .execute(
            Origin::Ui,
            Command::SetAccessMode {
                session_id: session_id.clone(),
                agent_name: mode.to_owned(),
                confirmation_token: None,
            },
        )
        .await
        .unwrap();
    let CommandResult::Session { snapshot, .. } = rig
        .core
        .execute(
            Origin::Ui,
            Command::ReadSession {
                session_id: session_id.clone(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected the current session");
    };
    assert_eq!(snapshot.access_mode.as_deref(), Some(mode));
    session_id
}

async fn callback(rig: &ScriptRig, session_id: &str, mode: &str) -> String {
    rig.core
        .execute(
            Origin::Ui,
            Command::SetAccessMode {
                session_id: session_id.to_owned(),
                agent_name: "accept-edits".to_owned(),
                confirmation_token: None,
            },
        )
        .await
        .unwrap();
    let mut events = rig.core.subscribe(None);
    rig.core
        .execute(
            Origin::Ui,
            Command::StartTurn {
                session_id: session_id.to_owned(),
                message: vec![json!({"type": "text", "text": "go"})],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap();
    // Subscribe before starting: the callback event establishes readiness without spending a fixed
    // number of polls while the real server/model is scheduled. This timeout is a deadlock watchdog.
    let callback_id = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while let Some(event) = events.next().await {
            if let CoreEvent::CallbackOpened {
                session_id: owner,
                callback_id,
                ..
            } = event
                && owner == session_id
            {
                return callback_id;
            }
        }
        panic!("approval event stream closed before the callback opened");
    })
    .await
    .expect("approval callback did not open");
    // Full access normally opens no ordinary tool card. An already pending card must still keep
    // its owner and answer origin when the person changes the mode before answering it.
    rig.core
        .execute(
            Origin::Ui,
            Command::SetAccessMode {
                session_id: session_id.to_owned(),
                agent_name: mode.to_owned(),
                confirmation_token: None,
            },
        )
        .await
        .unwrap();
    let CommandResult::Session { snapshot, .. } = rig
        .core
        .execute(
            Origin::Ui,
            Command::ReadSession {
                session_id: session_id.to_owned(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected the current session");
    };
    assert_eq!(snapshot.access_mode.as_deref(), Some(mode));
    callback_id
}

fn answer(session_id: &str, callback_id: &str, decision: &str) -> Command {
    Command::AnswerCallback {
        session_id: session_id.to_owned(),
        callback_id: callback_id.to_owned(),
        output: json!({"type": "approval", "decision": {"type": decision}}),
    }
}

fn answered_with_origin(rig: &mut vw_core_api::CoreSubscription, session_id: &str, origin: Origin) {
    let found = std::iter::from_fn(|| rig.try_next()).any(|event| {
        matches!(
            event,
            CoreEvent::CallbackAnswered { session_id: id, origin: actual, .. }
                if id == session_id && actual == origin
        )
    });
    assert!(found, "callback answer did not retain its origin");
}

#[tokio::test]
async fn approval_card_answers_keep_session_and_origin() {
    for mode in ["accept-edits", "auto-approve"] {
        approval_card_answers_in_mode(mode).await;
        println!("VERIFIED approval provenance in {mode}");
    }
}

async fn approval_card_answers_in_mode(mode: &str) {
    let (rig, _model) = real_core(
        "approval-provenance",
        &[],
        None,
        common::real_vibe::approval_callback_script(),
        |_| {},
    )
    .await;
    assert_eq!(
        rig.core.status().vibe_version.as_deref(),
        Some(include_str!("../../../../tools/public/codegen/vibe.pin").trim()),
        "public protocol tests must run the pinned real Vibe"
    );
    let first = session(&rig, mode).await;
    let second = session(&rig, mode).await;
    let mut events = rig.core.subscribe(None);

    let denied_id = callback(&rig, &first, mode).await;
    let foreign = rig
        .core
        .execute(Origin::Ui, answer(&second, &denied_id, "approve"))
        .await
        .unwrap_err();
    assert_eq!(foreign.code, ErrorCode::CallbackRefused);
    rig.core
        .execute(Origin::Ui, answer(&first, &denied_id, "deny"))
        .await
        .unwrap();
    answered_with_origin(&mut events, &first, Origin::Ui);
    let repeated = rig
        .core
        .execute(Origin::Ui, answer(&first, &denied_id, "approve"))
        .await
        .unwrap_err();
    // A completed turn can clear the card before this duplicate arrives. Both states refuse it.
    assert!(matches!(
        repeated.code,
        ErrorCode::CallbackRefused | ErrorCode::NotFound
    ));
    assert_eq!(
        rig.received()
            .iter()
            .filter(|method| method.as_str() == "callback/result")
            .count(),
        1,
        "foreign and duplicate answers never reach Vibe"
    );

    let approved_id = callback(&rig, &second, mode).await;
    rig.core
        .execute(Origin::Ui, answer(&second, &approved_id, "approve"))
        .await
        .unwrap();
    answered_with_origin(&mut events, &second, Origin::Ui);

    let third = session(&rig, mode).await;
    let debug_id = callback(&rig, &third, mode).await;
    rig.core
        .execute(Origin::DebugApi, answer(&third, &debug_id, "approve"))
        .await
        .unwrap();
    answered_with_origin(&mut events, &third, Origin::DebugApi);
    rig.core.shutdown().await;
}
