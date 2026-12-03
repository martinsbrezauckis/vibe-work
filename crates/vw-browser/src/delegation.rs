//! Browser tab-close delegation contract and metadata-only receipts.
//! Depends on serde and the session outcome; called by the core's native authorizer.

use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::sessions::{Actor, Outcome};

/// A current person-rule check retained by one pending native browser action.
pub type PendingRuleCheck = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// The refusal when the person's rule for an agent act could not be checked.
pub const RULE_CHECK_FAILED: &str =
    "Not run: the browser tool rule could not be checked. Ask the user to try the action again.";

/// A rule check that always refuses with [`RULE_CHECK_FAILED`]: what an authorizer returns when it cannot find the
/// rule that applies, so the agent act fails closed before any effect instead of running unchecked.
#[must_use]
pub fn rule_check_unavailable() -> PendingRuleCheck {
    Arc::new(|| Err(RULE_CHECK_FAILED.to_owned()))
}

/// Acts the agent may perform inside the user's delegated browser task.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct BrowserPermissions {}

/// A recognized act requiring delegation authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum DelegatedAct {
    /// Close a user-origin web tab during the delegated task.
    CloseUserTabs,
}

/// What authorized one act; a confirmation never creates a persistent permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum DelegationAuthority {
    /// The current chat access mode.
    AccessMode,
    /// A retained receipt from the removed tab-close setting.
    #[serde(rename = "closeUserTabs")]
    PreviousPermission,
    /// A native confirmation answered by the user for this act only.
    ConfirmedByYou,
}

/// One retained session receipt. Wording, form values, paths and query strings are never stored here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DelegationReceipt {
    /// Owning session.
    pub session_id: String,
    /// Completion time in milliseconds since the Unix epoch.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub at_ms: u64,
    /// Page host only.
    pub site: String,
    /// Recognized act.
    pub act: DelegatedAct,
    /// Authority used for the attempt.
    pub authority: DelegationAuthority,
    /// Whether the authorized act ran, failed, was refused by a changed page, or was stopped.
    pub outcome: Outcome,
}

/// Core-owned page admission and tab-close receipt storage.
pub trait DelegationAuthorizer: Send + Sync {
    /// Rechecks the concrete page's actor rights at the final native input boundary.
    fn page_authorized(&self, _page_key: &str, _actor: Actor) -> bool {
        true
    }

    /// Captures the current rule when an agent act starts (before its first attempt), then checks it when the act
    /// is queued for a focus retry and before each retry. `None` means this authorizer has no person rules (test
    /// authorizers) and keeps only the page check. An authorizer that has rules but cannot find the one that applies
    /// must return [`rule_check_unavailable`], never `None`: the agent act then refuses before any effect.
    fn pending_rule_check(&self, _page_key: &str) -> Option<PendingRuleCheck> {
        None
    }

    /// Whether the page's chat still holds Full access during a recording. This never overrides
    /// `protected_capture`: a shown protected value refuses the frame in every mode.
    fn protected_values_delegated(&self, _page_key: &str) -> bool {
        false
    }

    /// Persists a completed attempt's metadata. Test-only authorizers may keep receipts in session memory.
    ///
    /// # Errors
    /// The storage failure; callers retain the receipt in memory and report the failure after the act.
    fn record(&self, _receipt: &DelegationReceipt) -> Result<(), String> {
        Ok(())
    }

    /// Removes a deleted session's durable receipts.
    ///
    /// # Errors
    /// The storage failure, which the core reports without discarding other sessions' receipts.
    fn forget(&self, _session_id: &str) -> Result<(), String> {
        Ok(())
    }
}
