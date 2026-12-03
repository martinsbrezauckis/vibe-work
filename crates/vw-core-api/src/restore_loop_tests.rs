//! Run now uses the chat's own verified access mode, without asking for another prompt.
//! Uses the deterministic mux peer from the parent fixture; it never starts a model turn.

use super::{Command, Origin, Rig, json};
use serde_json::Value;

#[tokio::test]
async fn run_now_works_on_attached_and_reopened_chats_in_both_access_modes() {
    for mode in ["accept-edits", "auto-approve"] {
        for (surface, origin) in [("window", Origin::Ui), ("debug", Origin::DebugApi)] {
            let rig = Rig::new(&format!("loop-{mode}-{surface}")).await;
            rig.release();
            rig.core
                .shared
                .access
                .observe_runtime("chat", &json!({"activeApprovalPolicy":{"name":mode}}));
            for (loop_id, expected_resumes) in [("first", 1), ("attached", 1), ("reopened", 2)] {
                if loop_id == "reopened" {
                    rig.core.shared.channels.close("chat").await;
                    assert!(!rig.core.shared.channels.has_channel("chat"));
                }
                rig.core
                    .execute(
                        origin,
                        Command::Call {
                            method: "loops/run".into(),
                            params: json!({"sessionId":"chat", "loopId":loop_id}),
                            confirmation_token: None,
                        },
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    rig.resume_calls("chat"),
                    expected_resumes,
                    "{mode} {surface}"
                );
                assert_eq!(
                    rig.core.shared.access.remembered("chat").as_deref(),
                    Some(mode)
                );
            }
            let calls: Vec<Value> = std::fs::read_to_string(rig.home.join("calls"))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let runs: Vec<_> = calls
                .iter()
                .filter(|call| call["method"] == "loops/run")
                .collect();
            assert_eq!(runs.len(), 3);
            for (call, loop_id) in runs.into_iter().zip(["first", "attached", "reopened"]) {
                assert_eq!(
                    call["params"],
                    json!({"sessionId":"chat", "loopId":loop_id})
                );
            }
            assert!(!calls.iter().any(|call| call["method"] == "turn/start"));
            rig.finish().await;
        }
    }
}
