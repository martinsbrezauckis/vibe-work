//! Reopening a chat checks its project's command servers right before Vibe reads them, not before a
//! wait that can last a minute, and still refuses a lease held by another process.

use super::*;

/// Added by the old chat's still running work while the reopen waits for its own server's lease.
const STDIO_ENTRY: &str = "[[mcp_servers]]\nname='cmd'\ntransport='stdio'\ncommand='/bin/echo'\n";

#[tokio::test]
async fn a_command_server_added_during_the_handoff_wait_is_refused_before_resume() {
    let rig = Rig::new_with_marker("reopen-admit", None, Some("own-lease")).await;
    rig.release();
    rig.core.attach_session(Origin::Ui, "chat").await.unwrap();
    rig.core
        .forward(
            Origin::DebugApi,
            "session/history/clear",
            json!({"sessionId":"chat"}),
            None,
        )
        .await
        .unwrap();
    assert!(!rig.core.shared.channels.has_channel("chat"));
    let before = rig.resume_calls("chat");

    let core = rig.core.clone();
    let reopen = tokio::spawn(async move { core.attach_session(Origin::Ui, "chat").await });
    // The reopen passed its first check and waits for the lease of the server that still holds it.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !reopen.is_finished(),
        "the reopen did not wait for the lease"
    );
    let project = rig.root.join(".vibe");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("config.toml"), STDIO_ENTRY).unwrap();
    std::fs::write(rig.home.join("end-own-lease"), "").unwrap();

    let error = tokio::time::timeout(Duration::from_secs(10), reopen)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Denied);
    assert_eq!(
        error.server_code.as_deref(),
        Some("projectCommandServerBlocked")
    );
    assert_eq!(rig.resume_calls("chat"), before, "a resume reached Vibe");
    assert!(!rig.core.shared.channels.has_channel("chat"));
    rig.finish().await;
}

#[tokio::test]
async fn verified_restore_and_already_attached_channel_remain_usable() {
    let rig = Rig::new("verified").await;
    rig.release();
    rig.core.attach_session(Origin::Ui, "chat").await.unwrap();
    let key = rig.core.shared.channels.key_of("chat").unwrap();
    rig.core.attach_session(Origin::Ui, "chat").await.unwrap();
    assert_eq!(rig.core.shared.channels.key_of("chat"), Some(key));
    assert!(rig.core.shared.channels.has_channel("chat"));
    rig.finish().await;
}
