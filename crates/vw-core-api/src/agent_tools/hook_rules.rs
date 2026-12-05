//! Hook-only person-rule check and workspace roots from the same session contexts as its reader.
//! Depends on the session store and process contexts; called by the authenticated tool server.

use std::sync::Arc;

use serde_json::{Value, json};
use vw_agent_tools::wire::tools as names;

use crate::core::Shared;

pub(super) async fn answer(
    shared: &Arc<Shared>,
    tool: &str,
    args: &Value,
) -> Result<Value, String> {
    if tool == names::TOOL_POLICY {
        crate::ask::tool_calls::person_rule_in_hook(shared, args).await?;
        return Ok(json!({"allowed": true}));
    }
    roots(shared, args)
}

/// Resolves `key` as the parent session identifier (`Value::Null` defaults to `source`).
pub(crate) fn parent_session_id<'a>(
    payload: &'a Value,
    key: &str,
    source: &'a str,
    error: &str,
) -> Result<&'a str, String> {
    match &payload[key] {
        Value::Null => Ok(source),
        other => other
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .ok_or_else(|| error.to_owned()),
    }
}

fn roots(shared: &Shared, args: &Value) -> Result<Value, String> {
    let source = args["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256)
        .ok_or_else(|| "Not run: cannot check this chat's tool-rule roots.".to_owned())?;
    let owner = parent_session_id(
        args,
        "parentSessionId",
        source,
        "Not run: cannot check this chat's tool-rule roots.",
    )?;
    let contexts = crate::processes::contexts(&shared.store);
    let roots = contexts
        .iter()
        .find(|context| context.session_id == source)
        .or_else(|| contexts.iter().find(|context| context.session_id == owner))
        .map(|context| context.folders.as_slice())
        .unwrap_or_default();
    Ok(json!({"roots": roots}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feature_test_core::Fixture;

    #[tokio::test]
    async fn rule_roots_prefers_subchat_folders_and_falls_back_to_parent() {
        let f = Fixture::new().await;
        let parent = f.root.join("parent");
        let child = f.root.join("child");
        let child_extra = f.root.join("child-extra");
        std::fs::create_dir_all(&child_extra).unwrap();
        f.load("parent", &parent, &[], false);
        f.load("child", &child, std::slice::from_ref(&child_extra), false);

        let child_roots = answer(
            &f.core.shared,
            names::RULE_ROOTS,
            &json!({"sessionId":"child","parentSessionId":"parent"}),
        )
        .await
        .unwrap();
        assert_eq!(child_roots, json!({"roots":[child, child_extra]}));

        let fallback_roots = answer(
            &f.core.shared,
            names::RULE_ROOTS,
            &json!({"sessionId":"unloaded-child","parentSessionId":"parent"}),
        )
        .await
        .unwrap();
        assert_eq!(fallback_roots, json!({"roots":[parent]}));

        let empty_roots = answer(
            &f.core.shared,
            names::RULE_ROOTS,
            &json!({"sessionId":"unloaded-solo"}),
        )
        .await
        .unwrap();
        assert_eq!(empty_roots, json!({"roots":[]}));

        f.finish().await;
    }

    #[tokio::test]
    async fn rule_roots_rejects_missing_or_malformed_session_and_parent_ids() {
        let f = Fixture::new().await;
        let parent = f.root.join("parent");
        f.load("parent", &parent, &[], false);

        for invalid in [
            json!({}),
            json!({"sessionId":""}),
            json!({"sessionId":123}),
            json!({"sessionId":"a".repeat(257)}),
            json!({"sessionId":"parent","parentSessionId":""}),
            json!({"sessionId":"parent","parentSessionId":123}),
            json!({"sessionId":"parent","parentSessionId":"a".repeat(257)}),
        ] {
            assert!(
                answer(&f.core.shared, names::RULE_ROOTS, &invalid)
                    .await
                    .is_err(),
                "expected refusal for {invalid}"
            );
        }

        let with_null_parent = answer(
            &f.core.shared,
            names::RULE_ROOTS,
            &json!({"sessionId":"parent","parentSessionId":Value::Null}),
        )
        .await
        .unwrap();
        assert_eq!(with_null_parent, json!({"roots":[parent]}));

        f.finish().await;
    }

    #[tokio::test]
    async fn tool_policy_uses_subchat_own_project_rule_from_child_folder() {
        let f = Fixture::new().await;
        let parent = f.root.join("parent");
        let child = f.root.join("child");
        f.load("parent", &parent, &[], false);
        f.load("child", &child, &[], false);
        std::fs::create_dir_all(child.join(".vibe")).unwrap();
        std::fs::write(
            child.join(".vibe/config.toml"),
            "[tools.read_file]\npermission = \"never\"\n",
        )
        .unwrap();

        let child_denied = answer(
            &f.core.shared,
            names::TOOL_POLICY,
            &json!({
                "session_id":"child",
                "parent_session_id":"parent",
                "tool_call_id":"call-child",
                "tool_name":"file_system.read_file",
                "tool_input":{"path":"note.txt"}
            }),
        )
        .await;
        assert_eq!(
            child_denied,
            Err("Not run: your rule for read_file says Never.".to_owned())
        );

        let parent_allowed = answer(
            &f.core.shared,
            names::TOOL_POLICY,
            &json!({
                "session_id":"parent",
                "tool_call_id":"call-parent",
                "tool_name":"file_system.read_file",
                "tool_input":{"path":"note.txt"}
            }),
        )
        .await;
        assert_eq!(parent_allowed, Ok(json!({"allowed":true})));

        f.finish().await;
    }
}
