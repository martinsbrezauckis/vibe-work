use super::*;

/// PREDICT: a report naming another session neither marks the receipt nor blocks Vibe's own later report; a
/// report older than Vibe's tool-call limit no longer lets the receipt run.
#[tokio::test]
async fn only_a_fresh_report_of_the_receipts_own_session_counts() {
    let f = crate::feature_test_core::Fixture::new().await;
    f.load("s", &f.root.join("project"), &[], false);
    let shared = &f.core.shared;
    shared
        .agent_tools
        .as_ref()
        .unwrap()
        .table
        .for_session("s")
        .unwrap();
    shared
        .access
        .observe_runtime("s", &json!({"activeAgent":{"name":"auto-approve"}}));
    let payload = |call: &str| {
        json!({"session_id":"s", "tool_call_id":call,
        "tool_name":"mcp_vw.search", "tool_input":{"query":"needle"}})
    };
    let calls = super::super::calls(shared).unwrap();
    let mut args = issue(shared, &payload("call-1")).await.unwrap();
    let key = args[names::RECEIPT_FIELD].as_str().unwrap().to_owned();
    assert!(!mark(calls, &key, "search", "other", Origin::Fixture));
    assert!(mark(calls, &key, "search", "s", Origin::Fixture));
    assert!(take(shared, "s", "search", &mut args).is_ok());

    let mut stale = issue(shared, &payload("call-2")).await.unwrap();
    let key = stale[names::RECEIPT_FIELD].as_str().unwrap().to_owned();
    for receipt in calls.transports.lock().unwrap().iter_mut() {
        if receipt.key == key {
            let long_ago = std::time::Instant::now()
                .checked_sub(REPORTED_LIFETIME + Duration::from_secs(1))
                .unwrap();
            receipt.announced = Some((
                Announcement {
                    session: "s".into(),
                    origin: Origin::Fixture,
                },
                long_ago,
            ));
        }
    }
    assert_eq!(
        take(shared, "s", "search", &mut stale).err().as_deref(),
        Some(NOT_STARTED_BY_VIBE)
    );
    f.finish().await;
}
