//! Current person tool rule for a native browser input waiting on window focus.
use super::{Shared, explicit_rules, person_policy};
use std::sync::{Arc, Weak};
use vw_browser::delegation::PendingRuleCheck;
use vw_platform::sync::LockRecover as _;

/// The core can no longer be reached because Vibe Work is shutting down (the chat itself is not closed).
const CLOSING: &str = "Not run: Vibe Work is closing, so this browser input was not sent. Ask the user to reopen Vibe Work and try again.";

fn current(shared: &Shared, owner: &str) -> Result<explicit_rules::Rule, String> {
    let Some(tools) = shared.agent_tools.as_ref() else {
        return Ok(explicit_rules::Rule::Unset);
    };
    let context = person_policy::person_context(shared, owner, owner);
    // The rule table's own sentence already says what is wrong and what to do (a broken rule file, a check that
    // took too long); nothing is added to it here.
    let (rules, revisions) = tools.tool_asks.rules.lock_or_recover().read(&context);
    if shared.ask_grants.advance_revisions(&revisions) {
        shared.emit(super::super::grants::event(shared));
    }
    let rules = rules?;
    Ok(rules.for_names(&explicit_rules::governing("mcp_vw.browser_act")))
}

/// Rule authority from the authenticated hook for this one receipt, checked again at act start and retry.
pub(crate) fn receipt_browser_rule_check(
    shared: Weak<Shared>,
    owner: String,
    ask_approved: bool,
) -> PendingRuleCheck {
    Arc::new(move || {
        let shared = shared.upgrade().ok_or_else(|| CLOSING.to_owned())?;
        match current(&shared, &owner)? {
            explicit_rules::Rule::Never => Err(
                "Not run: the user's browser tool rule now says Never. Ask the user to change the rule before trying a new browser action.".to_owned(),
            ),
            explicit_rules::Rule::Ask if !ask_approved => Err(
                "Not run: the user's browser tool rule changed to Ask while input was waiting. Ask the user to approve a new browser action.".to_owned(),
            ),
            explicit_rules::Rule::Unset | explicit_rules::Rule::Ask => Ok(()),
        }
    })
}

pub(crate) fn pending_browser_rule_check(shared: Weak<Shared>, owner: String) -> PendingRuleCheck {
    let admitted = shared
        .upgrade()
        .ok_or_else(|| CLOSING.to_owned())
        .and_then(|shared| current(&shared, &owner));
    Arc::new(move || {
        let admitted = admitted.as_ref().map_err(Clone::clone)?;
        let shared = shared.upgrade().ok_or_else(|| CLOSING.to_owned())?;
        let now = current(&shared, &owner)?;
        match now {
            explicit_rules::Rule::Never => Err(
                "Not run: the user's browser tool rule now says Never. Ask the user to change the rule before trying a new browser action."
                    .to_owned(),
            ),
            explicit_rules::Rule::Ask if *admitted != explicit_rules::Rule::Ask => Err(
                "Not run: the user's browser tool rule changed to Ask while input was waiting. Ask the user to approve a new browser action."
                    .to_owned(),
            ),
            explicit_rules::Rule::Unset | explicit_rules::Rule::Ask => Ok(()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        let unapproved = receipt_browser_rule_check(shared.clone(), "rule-chat".into(), false);
        let approved = receipt_browser_rule_check(shared, "rule-chat".into(), true);
        assert!(unapproved().is_ok());
        let config = folder.join(".vibe/config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "[tools.vw_browser_act]\npermission = 'ask'\n").unwrap();
        assert!(unapproved().unwrap_err().contains("rule changed to Ask"));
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
