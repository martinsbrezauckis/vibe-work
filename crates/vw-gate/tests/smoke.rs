//! Public smoke test: every workspace crate compiles and links into one binary.
//!
//! `vw-gate` depends on the other `vw-*` crates named below (`vw-session` and `vw-supervisor` as
//! dev-dependencies), so reaching their public items from here proves the dependency graph builds and
//! links. Behavioural tests live in the private test tree.

#[test]
fn workspace_crates_link_and_report_a_role() {
    let roles = [
        vw_gate::CRATE_ROLE,
        vw_session::CRATE_ROLE,
        vw_rpc::CRATE_ROLE,
        vw_protocol::CRATE_ROLE,
        vw_supervisor::CRATE_ROLE,
        vw_platform::CRATE_ROLE,
        vw_mistral::CRATE_ROLE,
    ];
    for role in roles {
        assert_ne!(role, "");
    }
}

#[test]
fn native_plugin_switches_and_retired_project_methods_are_refused() {
    use vw_gate::{Class, DenyReason, InboundKind, classify, classify_server_request};
    for method in ["plugins/local/list", "plugins/local/setEnabled"] {
        assert_eq!(
            classify(method),
            Some(Class::Denied(DenyReason::InternalOnly)),
            "{method}"
        );
    }
    for method in [
        "projectLinks/create",
        "projectLinks/link",
        "projectLinks/picker/load",
        "projectLinks/picker/loadMore",
    ] {
        assert_eq!(
            classify(method),
            Some(Class::Denied(DenyReason::NotSupported)),
            "{method}"
        );
    }
    assert_eq!(classify_server_request("tools/call"), InboundKind::Denied);
}

#[test]
fn vibe314_approval_policy_has_a_gated_switch_and_full_access_confirmation() {
    use serde_json::json;
    use vw_gate::{Class, P1, TRUSTED_SURFACE_METHODS, classify, full_access_escalation};

    assert!(TRUSTED_SURFACE_METHODS.contains(&"session/approvalPolicy/update"));
    assert!(!TRUSTED_SURFACE_METHODS.contains(&"session/agent/update"));

    assert_eq!(
        classify("session/approvalPolicy/update"),
        Some(Class::Privileged(P1::ApprovalPolicyUpdate))
    );
    assert!(full_access_escalation(
        "session/approvalPolicy/update",
        &json!({"sessionId":"s", "approvalPolicy":"auto-approve"})
    ));
    assert!(full_access_escalation(
        "session/start",
        &json!({"agentConfig":{"approvalPolicy":"auto-approve"}})
    ));
    assert!(full_access_escalation(
        "config/write",
        &json!({"ops":[{"op":"set","path":"/default_approval_policy","value":"auto-approve"}]})
    ));
    assert!(!full_access_escalation(
        "session/agent/update",
        &json!({"sessionId":"s", "agentName":"default"})
    ));
}

#[test]
fn vibe_315_new_methods_are_explicitly_denied() {
    use vw_gate::{Class, DenyReason, classify};

    for method in [
        "projects/setRoots",
        "session/leftTurns/interrupt",
        "session/leftTurns/read",
        "session/mcpApp/callTool",
        "session/mcpApp/readResource",
        "voice/narrate",
        "voice/narrateCancel",
        "voice/transcribeCancel",
        "voice/transcribeStart",
        "voice/transcribeStop",
    ] {
        assert_eq!(
            classify(method),
            Some(Class::Denied(DenyReason::NoUserInterface)),
            "{method}"
        );
    }
    assert_eq!(classify("vibe315/unknown"), None);
}

#[test]
fn mark_unread_forwards_only_the_session_id_shape() {
    use serde_json::{Value, json};
    use std::future::{Future, ready};
    use vw_gate::{
        Class, Confirmation, ConfirmationRequest, Confirmer, Gate, GateConfig, Transport, classify,
    };
    use vw_rpc::RpcError;

    struct NoTransport;
    impl Transport for NoTransport {
        fn request(
            &self,
            _: &str,
            _: Value,
        ) -> impl Future<Output = Result<Value, RpcError>> + Send {
            ready(Ok(Value::Null))
        }
    }
    struct NoPrompt;
    impl Confirmer for NoPrompt {
        fn confirm(&self, _: &ConfirmationRequest) -> impl Future<Output = Confirmation> + Send {
            ready(Confirmation::Declined)
        }
    }
    let gate = Gate::new(NoTransport, NoPrompt, GateConfig::default());
    assert_eq!(classify("session/markAsUnseen"), Some(Class::Forwarded));
    assert!(
        gate.check("session/markAsUnseen", &json!({"sessionId":"a"}), None)
            .is_ok()
    );
    for params in [
        json!({}),
        json!({"sessionId":"a", "other":true}),
        json!(["a"]),
        json!({"sessionId": 2}),
    ] {
        assert!(
            gate.check("session/markAsUnseen", &params, None).is_err(),
            "{params}"
        );
    }
}

#[test]
fn retry_is_forwarded_for_the_persons_retry_action() {
    use vw_gate::{Class, classify};

    assert_eq!(classify("turn/retry"), Some(Class::Forwarded));
}
