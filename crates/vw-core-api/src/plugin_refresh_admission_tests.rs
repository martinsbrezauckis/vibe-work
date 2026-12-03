//! Admission marks for work that may have built a chat's runtime.
use super::Refresh;
use serde_json::json;
use std::time::Duration;
use vw_gate::GateError;
use vw_rpc::RpcError;

#[test]
fn work_is_started_before_it_is_sent_and_only_a_refusal_before_sending_undoes_it() {
    let refresh = Refresh::default();
    let params = json!({"sessionId": "s"});
    let admitted = |r: &Refresh| r.inner().admitted.contains_key("s");
    // A read never marks.
    drop(refresh.admission("session/read", &params));
    assert!(!admitted(&refresh));
    // Our gate refused it before sending: nothing started.
    refresh
        .admission("turn/start", &params)
        .refused_by(&GateError::Denied {
            method: "turn/start".into(),
            reason: vw_gate::DenyReason::Unclassified,
        });
    assert!(!admitted(&refresh));
    // Vibe's own error answer: Vibe may have built the runtime first, so the chat stays started.
    refresh
        .admission("turn/start", &params)
        .refused_by(&GateError::Transport(RpcError::Remote {
            method: "turn/start".into(),
            error: serde_json::from_value(json!({"code":"conflict","message":"no"})).unwrap(),
        }));
    assert!(admitted(&refresh));
    refresh.forget("s");
    assert!(!admitted(&refresh));
    // No answer (timeout): may have started.
    refresh
        .admission("turn/start", &params)
        .refused_by(&GateError::Transport(RpcError::Timeout {
            method: "turn/start".into(),
            id: 3,
            after: Duration::from_secs(30),
        }));
    assert!(admitted(&refresh));
    refresh.forget("s");
    // A cancelled caller drops the guard: started.
    drop(refresh.admission("session/turn/enqueue", &params));
    assert!(admitted(&refresh));
    // A later refusal does not undo an earlier mark.
    refresh
        .admission("turn/start", &params)
        .refused_by(&GateError::Denied {
            method: "turn/start".into(),
            reason: vw_gate::DenyReason::Unclassified,
        });
    assert!(admitted(&refresh));
    // Context injection and a queue replace also build Vibe's runtime.
    for method in ["session/context/inject", "session/turn/queue/replace"] {
        refresh.forget("s");
        drop(refresh.admission(method, &params));
        assert!(admitted(&refresh), "{method}");
    }
    // Started while a re-pin is still pending: reattached before the next send.
    refresh.forget("s");
    refresh.request("s");
    drop(refresh.admission("turn/start", &params));
    assert!(refresh.needs_reopen("s"));
}
