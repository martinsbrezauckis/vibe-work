//! A core authorizer that cannot find the page's rule must fail the agent act closed, never skip the check.
use super::*;

fn delegation(shared: Weak<Shared>) -> NativeDelegation {
    let dir = tempfile::tempdir().unwrap();
    NativeDelegation {
        shared,
        receipts: crate::browser_delegation_receipts::ReceiptStore::load(
            dir.path().join("receipts.json"),
        ),
    }
}

#[test]
fn a_missing_core_state_refuses_the_agent_act_instead_of_skipping_the_rule_check() {
    let authorizer = delegation(Weak::new());
    let check = authorizer
        .pending_rule_check("page")
        .expect("a rule check that refuses, not none");
    let reason = check().expect_err("the unchecked rule refuses");
    assert_eq!(reason, vw_browser::delegation::RULE_CHECK_FAILED);
    assert!(reason.starts_with("Not run:"), "{reason}");
}
