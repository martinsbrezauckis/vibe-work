//! Current person tool rule for a native browser input waiting on window focus.
use super::{
    Shared,
    explicit_rules::Rule,
    person_policy::{self, ToolRule},
};
use std::sync::{Arc, Weak};
use vw_browser::delegation::PendingRuleCheck;

/// The core can no longer be reached because Vibe Work is shutting down (the chat itself is not closed).
const CLOSING: &str = "Not run: Vibe Work is closing, so this browser input was not sent. Ask the user to reopen Vibe Work and try again.";
const NEVER: &str = "Not run: the user's browser tool rule now says Never. Ask the user to change the rule before trying a new browser action.";
const NEW_ASK: &str = "Not run: the user's browser tool rule changed to Ask while input was waiting. Ask the user to approve a new browser action.";
const CHANGED: &str = "Not run: the user's browser tool rule changed while input was waiting. Ask the user to approve a new browser action.";

fn current(shared: &Shared, owner: &str, source: &str) -> Result<ToolRule, String> {
    person_policy::current_tool_rule(shared, owner, source, "mcp_vw.browser_act")
}

/// Rule authority from the authenticated hook for this one receipt, checked again at act start and retry.
pub(crate) fn receipt_browser_rule_check(
    shared: Weak<Shared>,
    owner: String,
    source: String,
    admitted: ToolRule,
) -> PendingRuleCheck {
    Arc::new(move || {
        let shared = shared.upgrade().ok_or_else(|| CLOSING.to_owned())?;
        check(&admitted, &current(&shared, &owner, &source)?)
    })
}

pub(crate) fn pending_browser_rule_check(shared: Weak<Shared>, owner: String) -> PendingRuleCheck {
    let admitted = shared
        .upgrade()
        .ok_or_else(|| CLOSING.to_owned())
        .and_then(|shared| current(&shared, &owner, &owner));
    Arc::new(move || {
        let admitted = admitted.as_ref().map_err(Clone::clone)?;
        let shared = shared.upgrade().ok_or_else(|| CLOSING.to_owned())?;
        check(admitted, &current(&shared, &owner, &owner)?)
    })
}

fn check(admitted: &ToolRule, now: &ToolRule) -> Result<(), String> {
    match now.rule {
        Rule::Never => Err(NEVER.into()),
        Rule::Ask if !admitted.is_ask() => Err(NEW_ASK.into()),
        _ if admitted.is_ask() && admitted != now => Err(CHANGED.into()),
        Rule::Unset | Rule::Ask => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn rule_revision_queued_ask_rejects_a_changed_definition() {
        let fixture = crate::feature_test_core::Fixture::new().await;
        let folder = fixture.root.join("project");
        fixture.load("queued-chat", &folder, &[], false);
        let config = folder.join(".vibe/config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        let write_rule = |pattern: &str| {
            std::fs::write(
                &config,
                format!("[tools.vw_browser_act]\npermission = 'ask'\nallowlist = ['{pattern}']\n"),
            )
            .unwrap();
        };
        write_rule("first");
        let check = pending_browser_rule_check(
            Arc::downgrade(&fixture.core.shared),
            "queued-chat".to_owned(),
        );
        assert!(
            check().is_ok(),
            "unchanged rule must permit the queued check"
        );
        write_rule("second");
        let changed = check();
        std::fs::write(&config, "").unwrap();
        let removed = check();
        fixture.finish().await;
        for result in [changed, removed] {
            assert!(
                result
                    .unwrap_err()
                    .contains("rule changed while input was waiting")
            );
        }
    }

    #[tokio::test]
    async fn receipt_rule_check_uses_its_own_ask_approval_and_current_rule() {
        let fixture = crate::feature_test_core::Fixture::new().await;
        let folder = fixture.root.join("receipt-rule");
        fixture.load("rule-chat", &folder, &[], false);
        fixture.core.shared.access.observe_request(
            "session/agent/update",
            "rule-chat",
            &json!({"agentName":"accept-edits"}),
        );
        let shared = Arc::downgrade(&fixture.core.shared);
        let capture = || {
            let rule = current(&fixture.core.shared, "rule-chat", "rule-chat").unwrap();
            receipt_browser_rule_check(shared.clone(), "rule-chat".into(), "rule-chat".into(), rule)
        };
        let unapproved = capture();
        assert!(unapproved().is_ok());
        let config = folder.join(".vibe/config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "[tools.vw_browser_act]\npermission = 'ask'\n").unwrap();
        assert!(unapproved().unwrap_err().contains("rule changed to Ask"));
        let approved = capture();
        assert!(approved().is_ok());
        std::fs::write(&config, "[tools.vw_browser_act]\npermission = 'never'\n").unwrap();
        assert!(approved().unwrap_err().contains("rule now says Never"));
        fixture.finish().await;
    }

    #[tokio::test]
    async fn an_unchanged_ask_and_an_independent_chat_keep_their_own_rules() {
        let fixture = crate::feature_test_core::Fixture::new().await;
        let first = fixture.root.join("first");
        let second = fixture.root.join("second");
        fixture.load("first-chat", &first, &[], false);
        fixture.load("second-chat", &second, &[], false);
        for chat in ["first-chat", "second-chat"] {
            fixture.core.shared.access.observe_request(
                "session/agent/update",
                chat,
                &json!({"agentName":"accept-edits"}),
            );
        }
        let config = first.join(".vibe/config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "[tools.vw_browser_act]\npermission = 'ask'\n").unwrap();
        let first_check = pending_browser_rule_check(
            Arc::downgrade(&fixture.core.shared),
            "first-chat".to_owned(),
        );
        let second_check = pending_browser_rule_check(
            Arc::downgrade(&fixture.core.shared),
            "second-chat".to_owned(),
        );
        assert!(
            first_check().is_ok(),
            "an unchanged Ask must not revoke queued input"
        );
        assert!(second_check().is_ok());
        std::fs::write(&config, "[tools.vw_browser_act]\npermission = 'never'\n").unwrap();
        assert!(first_check().unwrap_err().contains("Never"));
        assert!(second_check().is_ok(), "another chat retains its own rule");
        fixture.finish().await;
    }
}
