//! Instruction writers share replacement guarantees across Settings and startup.
//! Uses isolated files and the actual writers; run by the core crate unit tests.

use super::write_atomic;
use crate::{Command, CommandResult, ErrorCode, Origin};
use serde_json::json;
use std::fs;

async fn apply_offline(core: &crate::Core) {
    let result = core
        .execute(
            Origin::Ui,
            Command::Instructions {
                request: crate::instructions_view::InstructionsRequest::Apply {
                    scope: crate::instructions_view::InstructionsScope::Personal,
                },
            },
        )
        .await
        .unwrap();
    let CommandResult::Instructions {
        result: crate::instructions_view::InstructionsResult::Applied { reopened, waiting },
    } = result
    else {
        panic!("Apply must report its refresh result")
    };
    assert_eq!(
        (reopened, waiting),
        (0, 0),
        "detached idle chats are neither reopened nor reported as busy"
    );
}

fn used_state(id: &str) -> serde_json::Value {
    json!({
        "session":{"id":id,"harness":"unified","createdAt":1,"bumpedAt":1,
            "status":{"type":"idle"}},
        "eventId":0,
        "turns":[{"id":"old","status":"completed"}],
        "history":[],
        "childSessions":[]
    })
}

#[tokio::test]
async fn applying_instructions_does_not_resume_an_owned_detached_child_for_a_continuation() {
    let core = crate::offline_core::start("instructions-owned-child").await;
    let mut parent = used_state("parent");
    parent["childSessions"] = json!([{"id":"child","status":{"type":"idle"}}]);
    let _ = core
        .shared
        .store
        .load(parent, vw_session::LoadKind::New)
        .unwrap();
    let _ = core
        .shared
        .store
        .load(used_state("child"), vw_session::LoadKind::New)
        .unwrap();
    apply_offline(&core).await;

    // A UI start first reads Vibe's interrupted turn. This offline control exercises the actual
    // app continuation path, whose current Stop generation may proceed to refresh and ownership.
    let generation = crate::stops::generation(&core.shared, "child");
    let error = core
        .forward_unless_stopped(
            "turn/start",
            json!({"sessionId":"child","message":[{"type":"text","text":"start"}],"injected":true}),
            generation,
        )
        .await
        .expect_err("an owned child is read-only while its parent owns the runtime");
    assert_eq!(error.code, ErrorCode::Denied);
    assert!(
        error
            .message
            .contains("Subagent chats are controlled by their parent chat")
    );
    assert!(!core.shared.channels.has_channel("child"));
    core.shutdown().await;
}

#[tokio::test]
async fn applying_instructions_does_not_revive_a_stopped_continuation() {
    let core = crate::offline_core::start("instructions-stopped-continuation").await;
    let _ = core
        .shared
        .store
        .load(used_state("s"), vw_session::LoadKind::New)
        .unwrap();
    let before_stop = crate::stops::generation(&core.shared, "s");
    crate::stops::stopped(&core.shared, "s");
    apply_offline(&core).await;

    let error = core
        .forward_unless_stopped(
            "turn/start",
            json!({"sessionId":"s","message":[{"type":"text","text":"old continuation"}],"injected":true}),
            before_stop,
        )
        .await
        .expect_err("work scheduled before Stop cannot be resumed by instruction refresh");
    assert!(crate::stops::refused_as_stopped(&error), "{error:?}");
    assert!(!core.shared.channels.has_channel("s"));
    core.shutdown().await;
}

#[test]
fn editor_replacement_ignores_stale_process_temp_names() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("AGENTS.md");
    let stale = home
        .path()
        .join(format!(".AGENTS.md.{}.tmp", std::process::id()));
    fs::write(&stale, "left by an interrupted save").unwrap();
    fs::write(&path, "before").unwrap();
    write_atomic(&path, "after").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "after");
    assert_eq!(
        fs::read_to_string(&stale).unwrap(),
        "left by an interrupted save"
    );
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 2);
}

#[test]
fn startup_replacement_ignores_stale_process_temp_names() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("AGENTS.md");
    let stale = home
        .path()
        .join(format!(".AGENTS.md.note.{}.tmp", std::process::id()));
    fs::write(&stale, "left by an interrupted startup").unwrap();
    fs::write(&path, "personal instructions").unwrap();
    crate::working_note::write(home.path(), true).unwrap();
    assert_eq!(
        crate::working_note::strip(&fs::read_to_string(&path).unwrap()),
        "personal instructions"
    );
    assert_eq!(
        fs::read_to_string(&stale).unwrap(),
        "left by an interrupted startup"
    );
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 2);
}

#[cfg(unix)]
#[test]
fn startup_and_editor_replacement_preserve_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("AGENTS.md");
    fs::write(&path, "personal instructions").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    crate::working_note::write(home.path(), true).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o640
    );
    write_atomic(&path, "edited instructions").unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 1);
}

#[test]
fn startup_and_editor_replacement_preserve_private_access() {
    use std::io::Write;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("AGENTS.md");
    let mut original = vw_platform::create_private_new(&path).unwrap();
    original.write_all(b"personal instructions").unwrap();
    drop(original);
    assert!(vw_platform::is_user_only(&path).unwrap());
    crate::working_note::write(home.path(), true).unwrap();
    assert!(vw_platform::is_user_only(&path).unwrap());
    write_atomic(&path, "edited instructions").unwrap();
    assert!(vw_platform::is_user_only(&path).unwrap());
    assert_eq!(fs::read_to_string(path).unwrap(), "edited instructions");
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 1);
}
