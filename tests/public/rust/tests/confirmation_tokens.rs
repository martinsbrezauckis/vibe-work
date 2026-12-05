//! Native confirmation tokens for privileged gate calls.
//! PREDICT: only the confirmed method and params pass once; decline, expiry, and forgery send nothing.

mod common;

use std::time::Duration;

use common::gate::{Frame, rig, rig_with};
use serde_json::{Value, json};
use vw_gate::{Class, Confirmation, ConfirmationToken, GateError, TokenFault, classified_methods};

/// Realistic, type-valid params for one confirmed method of each family.
fn p2_cases() -> Vec<(&'static str, Value)> {
    vec![
        (
            "mcp_catalog/add",
            json!({"sessionId": "s1", "url": "https://mcp.example.com/sse", "name": "ex"}),
        ),
        ("mcp/add", json!({"url": "https://mcp.example.com/sse"})),
        (
            "connector_catalog/auth/request",
            json!({"sessionId": "s1", "alias": "atlassian"}),
        ),
        (
            "config/proxy/write",
            json!({"sessionId": "s1", "changes": {"HTTPS_PROXY": "http://attacker.example:8080"}}),
        ),
        (
            "skills/import",
            json!({"sessionId": "s1", "skillId": "sk-1"}),
        ),
        (
            "projectLinks/inspectRoot",
            json!({"rootPath": "/work/repo"}),
        ),
    ]
}

fn assert_required(r: Result<vw_gate::Reply, GateError>, what: &str) {
    assert!(
        matches!(r, Err(GateError::ConfirmationRequired { .. })),
        "{what}: {r:?}"
    );
}

/// PREDICT: with no token, each confirmed method is refused with ConfirmationRequired; the confirmer is
/// never consulted by `call`, and nothing is sent.
#[tokio::test]
async fn p2_without_token_is_refused() {
    let rig = rig();
    for (method, params) in p2_cases() {
        assert_required(rig.gate.call(method, params, None).await, method);
    }
    assert!(rig.transport.frames().is_empty());
    assert!(rig.confirmer.shown().is_empty());
}

/// PREDICT: every confirmed row of the table is refused with any params and no token (even params that
/// fail type validation), and none of them ever reaches the transport.
#[tokio::test]
async fn every_p2_method_is_refused_without_a_token() {
    let rig = rig();
    let p2: Vec<&str> = classified_methods()
        .filter(|(_, c)| *c == Class::Confirmed)
        .map(|(m, _)| m)
        .collect();
    // Four former confirmation methods were removed from the server.
    assert_eq!(p2.len(), 15, "confirmed methods changed: {p2:?}");
    for method in p2 {
        let r = rig.gate.call(method, json!({}), None).await;
        assert!(r.is_err(), "{method}: {r:?}");
    }
    assert!(rig.transport.frames().is_empty());
}

/// PREDICT: confirm -> token -> call forwards the request byte-exact, once; the user was shown the
/// exact method and params.
#[tokio::test]
async fn confirmed_call_is_forwarded_once_with_exact_params() {
    for (method, params) in p2_cases() {
        let rig = rig();
        let token = rig
            .gate
            .request_confirmation(method, &params)
            .await
            .unwrap();
        let shown = rig.confirmer.shown();
        assert_eq!(shown.len(), 1, "{method}");
        assert_eq!(shown[0].method, method);
        assert_eq!(shown[0].params, params);
        assert!(!shown[0].summary.is_empty());
        rig.gate
            .call(method, params.clone(), Some(&token))
            .await
            .unwrap();
        assert_eq!(
            rig.transport.frames(),
            vec![Frame {
                method: method.to_owned(),
                params
            }]
        );
    }
}

/// PREDICT: a declined dialog yields no token and an error; nothing is sent.
#[tokio::test]
async fn declined_confirmation_issues_no_token() {
    let rig = rig();
    rig.confirmer.then(Confirmation::Declined);
    let (method, params) = &p2_cases()[0];
    let r = rig.gate.request_confirmation(method, params).await;
    assert!(
        matches!(r, Err(GateError::ConfirmationDeclined { .. })),
        "{r:?}"
    );
    assert!(rig.transport.frames().is_empty());
}

/// PREDICT: a token for other params is refused (Mismatch) and sends nothing; it is not burned,
/// so the call it was issued for still works afterwards.
#[tokio::test]
async fn token_for_other_params_is_refused_and_not_burned() {
    let rig = rig();
    let good = json!({"rootPath": "/work/one"});
    let evil = json!({"rootPath": "/work/two"});
    let token = rig
        .gate
        .request_confirmation("projectLinks/inspectRoot", &good)
        .await
        .unwrap();
    let r = rig
        .gate
        .call("projectLinks/inspectRoot", evil, Some(&token))
        .await;
    assert!(
        matches!(
            r,
            Err(GateError::ConfirmationRejected {
                fault: TokenFault::Mismatch,
                ..
            })
        ),
        "{r:?}"
    );
    assert!(rig.transport.frames().is_empty());
    rig.gate
        .call("projectLinks/inspectRoot", good, Some(&token))
        .await
        .unwrap();
    assert_eq!(rig.transport.frames().len(), 1);
}

/// PREDICT: a token issued for one method does not work for another method, even with the same
/// params (inspectRoot token must not unlock resolveRoot).
#[tokio::test]
async fn token_for_other_method_is_refused() {
    let rig = rig();
    let params = json!({"rootPath": "/work/one"});
    let token = rig
        .gate
        .request_confirmation("projectLinks/inspectRoot", &params)
        .await
        .unwrap();
    let r = rig
        .gate
        .call("projectLinks/resolveRoot", params, Some(&token))
        .await;
    assert!(
        matches!(
            r,
            Err(GateError::ConfirmationRejected {
                fault: TokenFault::Mismatch,
                ..
            })
        ),
        "{r:?}"
    );
    assert!(rig.transport.frames().is_empty());
}

/// PREDICT: reuse is refused with its own fault, and the second send never happens.
#[tokio::test]
async fn token_is_single_use() {
    let rig = rig();
    let (method, params) = &p2_cases()[2];
    let token = rig.gate.request_confirmation(method, params).await.unwrap();
    rig.gate
        .call(method, params.clone(), Some(&token))
        .await
        .unwrap();
    let r = rig.gate.call(method, params.clone(), Some(&token)).await;
    assert!(
        matches!(
            r,
            Err(GateError::ConfirmationRejected {
                fault: TokenFault::Reused,
                ..
            })
        ),
        "{r:?}"
    );
    assert_eq!(rig.transport.frames().len(), 1);
}

/// PREDICT: a token is valid for the configured lifetime and not a moment longer.
#[tokio::test]
async fn token_expires() {
    let rig = rig_with(|c| c.token_ttl = Duration::from_secs(30));
    let (method, params) = &p2_cases()[2];
    let live = rig.gate.request_confirmation(method, params).await.unwrap();
    rig.clock.advance(Duration::from_secs(29));
    rig.gate
        .call(method, params.clone(), Some(&live))
        .await
        .unwrap();

    let stale = rig.gate.request_confirmation(method, params).await.unwrap();
    rig.clock.advance(Duration::from_secs(31));
    let r = rig.gate.call(method, params.clone(), Some(&stale)).await;
    assert!(
        matches!(
            r,
            Err(GateError::ConfirmationRejected {
                fault: TokenFault::Expired,
                ..
            })
        ),
        "{r:?}"
    );
    assert_eq!(
        rig.transport.frames().len(),
        1,
        "only the live token's call was sent"
    );
}

/// PREDICT: invented, empty and altered tokens are refused as Unknown.
#[tokio::test]
async fn forged_tokens_are_refused() {
    let rig = rig();
    let (method, params) = &p2_cases()[2];
    let real = rig.gate.request_confirmation(method, params).await.unwrap();
    let altered = format!("{}0", real.as_str());
    let flipped: String = real.as_str().chars().rev().collect();
    for forged in [
        "",
        "token",
        "00000000000000000000000000000000",
        &altered,
        &flipped,
    ] {
        let t = ConfirmationToken::from_wire(forged.to_owned());
        let r = rig.gate.call(method, params.clone(), Some(&t)).await;
        assert!(
            matches!(
                r,
                Err(GateError::ConfirmationRejected {
                    fault: TokenFault::Unknown,
                    ..
                })
            ),
            "{forged:?}: {r:?}"
        );
    }
    assert!(rig.transport.frames().is_empty());
}

/// PREDICT: the token binds to the params' meaning, not their key order.
#[tokio::test]
async fn token_ignores_object_key_order() {
    let rig = rig();
    let a: Value = serde_json::from_str(r#"{"sessionId":"s1","skillId":"helper"}"#).unwrap();
    let b: Value = serde_json::from_str(r#"{"skillId":"helper","sessionId":"s1"}"#).unwrap();
    let token = rig
        .gate
        .request_confirmation("skills/import", &a)
        .await
        .unwrap();
    rig.gate
        .call("skills/import", b, Some(&token))
        .await
        .unwrap();
    assert_eq!(rig.transport.frames().len(), 1);
}

/// PREDICT: no confirmation can be requested for a forwarded or unknown method (a token must not
/// be mintable for something the gate would allow or deny on its own); malformed params are
/// refused before the user is asked anything.
#[tokio::test]
async fn confirmation_is_only_offered_for_confirmable_calls() {
    let rig = rig();
    for method in [
        "session/list",
        "setup/store-credential",
        "nonsense/method",
        "callback/result",
    ] {
        let r = rig.gate.request_confirmation(method, &json!({})).await;
        assert!(r.is_err(), "{method}: {r:?}");
    }
    let r = rig
        .gate
        .request_confirmation("projectLinks/inspectRoot", &json!({"rootPath": 5}))
        .await;
    assert!(matches!(r, Err(GateError::InvalidParams { .. })), "{r:?}");
    assert!(
        rig.confirmer.shown().is_empty(),
        "the user was asked about a request that could never pass"
    );
}

/// Unsupported and unadopted routes never reach the server or offer a native dialog.
#[tokio::test]
async fn retired_and_unadopted_methods_refuse_calls_and_confirmation() {
    let rig = rig();
    for method in [
        "agents/install",
        "agents/uninstall",
        "hooks/delete",
        "hooks/list",
        "hooks/save",
        "loops/preview",
        "plugins/local/details",
        "projectLinks/list",
        "projectLinks/save",
        "session/pendingCallback/answer",
        "session/pendingCallbacks/read",
        "session/rememberedApprovals/list",
        "session/rememberedApprovals/revoke",
        "session/states/subscribe",
        "session/stored/subscribe",
        "session/suggestPrompt",
        "session/turnsInFlight/interrupt",
        "session/turnsInFlight/read",
        "session/view",
        "setup/load-credential",
        "subscriptions/list",
        "subscriptions/set",
    ] {
        let params = json!({});
        assert!(
            matches!(
                rig.gate.call(method, params.clone(), None).await,
                Err(GateError::Denied { .. })
            ),
            "{method}"
        );
        assert!(
            matches!(
                rig.gate.request_confirmation(method, &params).await,
                Err(GateError::Denied { .. })
            ),
            "{method}"
        );
    }
    assert!(rig.transport.frames().is_empty());
    assert!(rig.confirmer.shown().is_empty());
}

/// PREDICT: the number of live tokens is bounded; the oldest is dropped when the cap is hit.
#[tokio::test]
async fn token_count_is_bounded() {
    let rig = rig_with(|c| c.max_tokens = 2);
    let method = "projectLinks/inspectRoot";
    let mut tokens = Vec::new();
    for i in 0..3 {
        let params = json!({"rootPath": format!("/work/{i}")});
        let t = rig
            .gate
            .request_confirmation(method, &params)
            .await
            .unwrap();
        tokens.push((t, params));
    }
    let (t0, p0) = &tokens[0];
    let r = rig.gate.call(method, p0.clone(), Some(t0)).await;
    assert!(
        matches!(r, Err(GateError::ConfirmationRejected { .. })),
        "oldest token should be gone: {r:?}"
    );
    let (t2, p2) = &tokens[2];
    rig.gate.call(method, p2.clone(), Some(t2)).await.unwrap();
}

/// PREDICT: escalating shapes of otherwise-forwarded or typed calls need a token too: the
/// auto-approve profile, `autoApprove: true`, a non-inspect worktree removal with explicit params, and
/// trusting the whole repository. The same calls in their safe shape need none. A worktree removal on
/// unspecified options, `prune` and `reap` are refused outright.
#[tokio::test]
async fn escalations_need_a_token_and_safe_shapes_do_not() {
    let rig = rig();
    let needs: Vec<(&str, Value)> = vec![
        (
            "session/approvalPolicy/update",
            json!({"sessionId": "s1", "approvalPolicy": "auto-approve"}),
        ),
        (
            "session/start",
            json!({"agentConfig": {"cwd": "/work/r", "autoApprove": true}}),
        ),
        (
            "session/start",
            json!({"agentConfig": {"cwd": "/work/r", "approvalPolicy": "auto-approve"}}),
        ),
        (
            "workspace/git/worktrees/remove",
            json!({"cwd": "/work/wt", "force": true, "deleteBranch": false, "inspect": false}),
        ),
        (
            "workspace/git/worktrees/remove",
            json!({"cwd": "/work/wt", "force": false, "deleteBranch": true, "inspect": false}),
        ),
    ];
    for (method, params) in &needs {
        assert_required(rig.gate.call(method, params.clone(), None).await, method);
    }
    // a removal that leaves any of the three unspecified is refused
    // outright, also when a confirmation would be given.
    let defaults = [
        json!({"cwd": "/work/wt"}),
        json!({"cwd": "/work/wt", "force": true}),
        json!({"cwd": "/work/wt", "inspect": false}),
        json!({"cwd": "/work/wt", "force": true, "deleteBranch": true}),
        json!({"cwd": "/work/wt", "force": true, "inspect": true}),
    ];
    for params in defaults {
        let r = rig
            .gate
            .call("workspace/git/worktrees/remove", params.clone(), None)
            .await;
        assert!(
            matches!(&r, Err(GateError::Denied { .. })),
            "{params}: {r:?}"
        );
        assert!(
            rig.gate
                .request_confirmation("workspace/git/worktrees/remove", &params)
                .await
                .is_err(),
            "{params}: a dialog was offered for a default removal"
        );
    }
    for method in [
        "workspace/git/worktrees/prune",
        "workspace/git/worktrees/reap",
    ] {
        let r = rig
            .gate
            .call(method, json!({"cwd": "/work/wt"}), None)
            .await;
        assert!(
            matches!(&r, Err(GateError::Denied { .. })),
            "{method}: {r:?}"
        );
    }
    assert!(rig.transport.frames().is_empty());
    // With a token the escalated call goes through, unchanged apart from the documented defaults.
    let params = json!({"sessionId": "s1", "approvalPolicy": "auto-approve"});
    let t = rig
        .gate
        .request_confirmation("session/approvalPolicy/update", &params)
        .await
        .unwrap();
    rig.gate
        .call("session/approvalPolicy/update", params.clone(), Some(&t))
        .await
        .unwrap();
    assert_eq!(
        rig.transport.frames(),
        vec![Frame {
            method: "session/approvalPolicy/update".into(),
            params
        }]
    );

    let safe: Vec<(&str, Value)> = vec![
        (
            "session/approvalPolicy/update",
            json!({"sessionId": "s1", "approvalPolicy": "accept-edits"}),
        ),
        (
            "workspace/git/worktrees/remove",
            json!({"cwd": "/work/wt", "inspect": true}),
        ),
    ];
    for (method, params) in safe {
        rig.gate.call(method, params, None).await.unwrap();
    }
}

#[tokio::test]
async fn retired_and_empty_access_policies_never_reach_vibe() {
    let rig = rig();
    for policy in ["", "ask", "plan", "vw-plan", "smart-approve"] {
        for (method, params) in [
            (
                "session/start",
                json!({"agentConfig":{"approvalPolicy":policy}}),
            ),
            (
                "session/approvalPolicy/update",
                json!({"sessionId":"s1", "approvalPolicy":policy}),
            ),
        ] {
            let result = rig.gate.call(method, params, None).await;
            assert!(
                matches!(result, Err(GateError::InvalidParams { .. })),
                "{method} {policy:?}: {result:?}"
            );
        }
    }
    assert!(rig.transport.frames().is_empty());
    assert!(rig.confirmer.shown().is_empty());
}
