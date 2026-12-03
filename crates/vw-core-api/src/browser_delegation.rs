//! Browser access-mode delegation receipts and the inert legacy permissions API.
//! Depends on browser delegation, private atomic storage and loaded session ownership.
//! Called by legacy permission requests, tab-close tools and browser startup.

use std::path::PathBuf;
use std::sync::{Arc, Weak};

use vw_browser::delegation::{BrowserPermissions, DelegationAuthorizer, PendingRuleCheck};

use crate::browser_view::BrowserResult;
use crate::core::Shared;
use crate::error::{CoreError, ErrorCode};

fn path(shared: &Shared) -> Result<PathBuf, CoreError> {
    shared
        .config
        .preview
        .as_ref()
        .map(|setup| setup.config.storage_root.join("browser-permissions.json"))
        .ok_or_else(|| CoreError::new(ErrorCode::Denied, "the browser is not available"))
}

/// Legacy permission requests have no authority and never write a settings file.
pub(crate) fn settings(
    shared: &Shared,
    _permissions: Option<BrowserPermissions>,
) -> Result<BrowserResult, CoreError> {
    path(shared)?;
    Ok(BrowserResult::Permissions {
        permissions: BrowserPermissions::default(),
    })
}

struct NativeDelegation {
    shared: Weak<Shared>,
    receipts: crate::browser_delegation_receipts::ReceiptStore,
}

impl DelegationAuthorizer for NativeDelegation {
    fn pending_rule_check(&self, page_key: &str) -> Option<PendingRuleCheck> {
        // Core always has person rules: a missing state, preview or page owner fails the agent act closed.
        let Some(owner) = self.shared.upgrade().and_then(|shared| {
            shared
                .preview
                .as_ref()
                .and_then(|hub| hub.service.owner_session_id(page_key))
        }) else {
            return Some(vw_browser::delegation::rule_check_unavailable());
        };
        Some(crate::ask::tool_calls::pending_browser_rule_check(
            self.shared.clone(),
            owner,
        ))
    }

    fn page_authorized(&self, page_key: &str, actor: vw_browser::Actor) -> bool {
        let Some(shared) = self.shared.upgrade() else {
            return false;
        };
        let Some(hub) = shared.preview.as_ref() else {
            return false;
        };
        let Some(owner) = hub.service.owner_session_id(page_key) else {
            return false;
        };
        shared.store.view(&owner).is_some()
            && (actor != vw_browser::Actor::Agent
                || (shared.browser_settings.enabled()
                    && shared.asks.question_hold(&owner).is_none()
                    && !shared
                        .paused_tools
                        .is_paused(&owner, crate::paused_tools::BROWSER)
                    && crate::browser_tabs::agent_page_allowed(&hub.service, &owner, page_key)))
    }

    /// Protected field values are delegated only to a Full access chat that owns the page.
    fn protected_values_delegated(&self, page_key: &str) -> bool {
        let Some(shared) = self.shared.upgrade() else {
            return false;
        };
        let Some(owner) = shared
            .preview
            .as_ref()
            .and_then(|hub| hub.service.owner_session_id(page_key))
        else {
            return false;
        };
        crate::chrome_control::chat_mode(&shared, &owner)
            .as_deref()
            .and_then(vw_ask::chrome::Tier::from_mode)
            == Some(vw_ask::chrome::Tier::FullAccess)
    }

    fn record(&self, receipt: &vw_browser::delegation::DelegationReceipt) -> Result<(), String> {
        let shared = self
            .shared
            .upgrade()
            .ok_or_else(|| "browser is closed".to_owned())?;
        let owner = shared
            .preview
            .as_ref()
            .and_then(|hub| hub.service.owner_session_id(&receipt.session_id))
            .ok_or_else(|| "browser page has no owning chat".to_owned())?;
        let mut row = receipt.clone();
        row.session_id = owner;
        self.receipts.record(row)
    }

    fn forget(&self, session_id: &str) -> Result<(), String> {
        self.receipts.forget(session_id)
    }
}

/// Installs the tab-close receipt store on the browser.
pub(crate) fn install(shared: &Arc<Shared>) {
    if let Some(hub) = &shared.preview {
        let Ok(settings_path) = path(shared) else {
            return;
        };
        let receipts = crate::browser_delegation_receipts::ReceiptStore::load(
            settings_path.with_file_name("browser-delegation-receipts.json"),
        );
        hub.browser
            .sessions()
            .restore_delegation_receipts(receipts.all());
        hub.browser
            .set_delegation_authorizer(Arc::new(NativeDelegation {
                shared: Arc::downgrade(shared),
                receipts,
            }));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "browser_delegation_rule_tests.rs"]
mod rule_tests;
