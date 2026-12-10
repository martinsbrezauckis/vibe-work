//! The MCP tool-receipt hook route (`server::hook_receipt`) holds a hook to its Vibe turn like every other route: a late
//! pre-tool hook of a turn the person's Stop ended is refused for a browser tool (no receipt is issued) and for the
//! other Vibe Work tools, however the denied entry was kept. See `stops_hook_turn_tests.rs` for the Stop sequences.
use crate::stops::script_processes;
use serde_json::{Value, json};
use vw_procmon::{ProcessRef, ProcessState, StartToken};

const SERVER: ProcessRef = ProcessRef {
    pid: 4242,
    start: StartToken(777),
};

fn unreadable(_: ProcessRef) -> ProcessState {
    ProcessState::Unreadable
}

fn late_hook(tool: &str) -> Value {
    json!({"session_id":"s","tool_call_id":"call","tool_name":tool,
        "tool_input":{"action":"navigate","url":"http://localhost/"},
        "vw_hook_turn":{"turnId":"t1","pid":SERVER.pid,"startToken":SERVER.start.0}})
}

fn load(shared: &crate::core::Shared, turn: &str) {
    let _ = shared.store.load(
        json!({"session":{"id":"s","harness":"unified","cwd":"/w",
                "status":{"type":"running","activeTurnId":turn}},
            "turns":[{"id":turn,"status":"in_progress"}],"history":[]}),
        vw_session::LoadKind::New,
    );
}

/// Stop T1, accept T2, with the system unable to read the server's entry (the re-review's lookup case).
#[tokio::test]
async fn a_late_hook_of_a_stopped_turn_gets_no_receipt_from_the_mcp_route_even_when_the_server_cannot_be_read()
 {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    script_processes(shared, Some(SERVER), unreadable);
    load(shared, "t1");
    crate::stops::stopped(shared, "s");
    crate::stops::aim(shared, "s", Some("t1"));
    crate::stops::finished(shared, &["s".to_owned()], true);
    crate::stops::sent(
        shared,
        None,
        crate::stops::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"t2"}}),
    );
    for tool in [
        "mcp_vw.browser_act",
        "mcp_vw.process_start",
        "mcp_vw.secret_run",
    ] {
        assert_eq!(
            super::server::hook_receipt(shared, &late_hook(tool))
                .await
                .err()
                .as_deref(),
            Some(crate::stops::STOPPED_HOOK),
            "late {tool} of T1"
        );
    }
    f.finish().await;
}
