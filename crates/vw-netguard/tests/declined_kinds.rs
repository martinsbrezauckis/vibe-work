//! A decline carries its kind from the same result as the decision: a name that cannot be resolved is not a policy
//! refusal, and no decision, text or lookup changes.
//!
//! PREDICT (before the change): `decide_typed` and `Declined` did not exist, so a name that could not be resolved read
//! as the same refusal text as a forbidden address, and the guard answered both with one 403 page.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/decide_cases.rs"]
mod cases;

use vw_netguard::decide::{DeclinedKind, decide_for, decide_typed};

#[tokio::test]
async fn the_typed_decision_is_the_decision_with_a_kind() {
    for (label, browser, host, expected) in cases::cases() {
        let scope = cases::Scopes { browser };
        let typed = decide_typed(&cases::Names, &scope, host, 443, None, false, false).await;
        let plain = decide_for(&cases::Names, &scope, host, 443, None, false, false).await;
        assert_eq!(
            typed
                .as_ref()
                .map(|a| a[0].to_string())
                .map_err(|d| d.text.clone()),
            expected,
            "{label}"
        );
        assert_eq!(
            plain.map(|a| a[0].to_string()),
            expected,
            "{label}: decide_for is unchanged"
        );
        let kind = typed.err().map(|declined| declined.kind);
        let wanted = match host {
            "gone.test" | "empty.test" => Some(DeclinedKind::NameNotFound),
            "slow.test" => Some(DeclinedKind::NameTimedOut),
            _ if expected.is_err() => Some(DeclinedKind::Policy),
            _ => None,
        };
        assert_eq!(kind, wanted, "{label}");
    }
}
