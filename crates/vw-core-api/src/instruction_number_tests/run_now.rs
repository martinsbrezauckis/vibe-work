//! Run now opens a closed chat and checks the Developer permissions switch before a loop starts, including when the
//! switch changes while the reopened chat is being prepared.
use super::Rig;

#[tokio::test]
async fn run_now_in_a_closed_chat_opens_it_on_the_newest_developer_switch() {
    let rig = Rig::new("run-now-closed").await;
    rig.attach("used-open").await;
    assert!(rig.core.shared.channels.close("used-open").await);
    // A Developer permissions switch is published while the chat is closed: it changed the config Vibe reads when it
    // opens a chat.
    rig.core.shared.channels.bump_switch_generation();
    rig.send_with("loops/run", "used-open").await.unwrap();
    let methods = rig.methods("used-open");
    let resumes: Vec<usize> = methods
        .iter()
        .enumerate()
        .filter(|(_, method)| *method == "session/resume")
        .map(|(index, _)| index)
        .collect();
    let run = methods
        .iter()
        .position(|method| method == "loops/run")
        .expect("the loop run was sent");
    assert_eq!(
        resumes.len(),
        2,
        "the chat was opened for the loop run: {methods:?}"
    );
    assert!(resumes[1] < run, "{methods:?}");
    assert!(
        !rig.core.shared.channels.switch_stale("used-open"),
        "the chat the loop run opened follows the newest switch"
    );
    rig.finish().await;
}

#[tokio::test]
async fn run_now_refuses_a_developer_switch_after_reopening_before_dispatch() {
    let rig = Rig::new("run-now-switch-after-reopen").await;
    rig.attach("used-open").await;
    assert!(rig.core.shared.channels.close("used-open").await);
    rig.hold("session/approvalPolicy/update");
    let sending = rig.send_task("loops/run", "used-open");
    rig.reached("session/approvalPolicy/update").await;
    assert!(rig.core.shared.channels.key_of("used-open").is_some());
    rig.core.shared.channels.bump_switch_generation();
    assert!(rig.core.shared.channels.switch_stale("used-open"));
    rig.release("session/approvalPolicy/update");
    let error = sending.await.unwrap().unwrap_err();
    assert_eq!(
        error.server_code.as_deref(),
        Some("developerSwitchNotApplied")
    );
    assert_eq!(rig.count("loops/run", "used-open"), 0);
    rig.send_with("loops/run", "used-open").await.unwrap();
    assert_eq!(rig.count("loops/run", "used-open"), 1);
    assert!(!rig.core.shared.channels.switch_stale("used-open"));
    rig.finish().await;
}

#[tokio::test]
async fn run_now_in_an_open_chat_applies_an_older_developer_switch_first() {
    let rig = Rig::new("run-now-open-older-switch").await;
    rig.attach("used-open").await;
    rig.core.shared.channels.bump_switch_generation();
    assert!(rig.core.shared.channels.switch_stale("used-open"));
    rig.send_with("loops/run", "used-open").await.unwrap();
    assert_eq!(rig.count("loops/run", "used-open"), 1);
    rig.expect_count("config/reload", "used-open", 1);
    assert!(
        !rig.core.shared.channels.switch_stale("used-open"),
        "loops/run applied the newer switch"
    );
    rig.finish().await;
}
