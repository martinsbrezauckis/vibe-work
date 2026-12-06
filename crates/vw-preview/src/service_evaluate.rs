//! Mounted-page script admission. Depends on the service's page lock and the caller's host authority callback.
//! Browser dispatch and ordinary preview reads share this route; released mounts are never recreated.

use std::sync::Arc;

use crate::{EngineError, MountId, PreviewError, PreviewService};

impl PreviewService {
    /// Saves the current window focus before a keyboard preparation script can focus the page.
    /// # Errors
    /// The mount was replaced or the engine could not save focus.
    pub async fn preserve_keyboard_focus(
        &self,
        id: &MountId,
    ) -> Result<Option<crate::KeyboardFocus>, PreviewError> {
        if self.page_mount(&id.session_id).as_ref() != Some(id) {
            return Err(EngineError::NotMounted.into());
        }
        Ok(self
            .bounded(
                "saving keyboard focus",
                self.engine.preserve_keyboard_focus(id),
            )
            .await?)
    }

    /// Checks whether the mounted preview currently has a native menu open.
    ///
    /// # Errors
    /// A closed mount or an unavailable native check.
    pub async fn select_menu_open(&self, session_id: &str) -> Result<bool, PreviewError> {
        let _activity = self.session_lock(session_id).await;
        let id = self
            .page_mount(session_id)
            .ok_or(PreviewError::NothingOpen)?;
        Ok(self
            .bounded("checking a native menu", self.engine.select_menu_open(&id))
            .await?)
    }

    /// Reads native request observations without evaluating page code.
    ///
    /// # Errors
    /// Replaced mount, unsupported engine or native read failure.
    pub async fn network_records(&self, id: &MountId) -> Result<serde_json::Value, PreviewError> {
        let _activity = self.session_lock(&id.session_id).await;
        if self.page_mount(&id.session_id).as_ref() != Some(id) {
            return Err(EngineError::NotMounted.into());
        }
        Ok(self
            .bounded("read requests", self.engine.network_records(id))
            .await?)
    }

    /// Prints only the current authorized mount; released pages are never recreated.
    ///
    /// # Errors
    /// A hidden/protected page, replaced mount, engine failure or timeout.
    pub async fn print_pdf_on_mount(&self, id: &MountId) -> Result<Vec<u8>, PreviewError> {
        let _activity = self.session_lock(&id.session_id).await;
        if self.page_mount(&id.session_id).as_ref() != Some(id) {
            return Err(EngineError::NotMounted.into());
        }
        if self.shots_blocked(&id.session_id) {
            return Err(PreviewError::Image(crate::browse::SHOTS_BLOCKED.to_owned()));
        }
        self.require_visible_screenshot(&id.session_id)?;
        Ok(tokio::time::timeout(
            std::time::Duration::from_secs(36),
            self.engine.print_pdf(id),
        )
        .await
        .map_err(|_| EngineError::Timeout("saving the PDF".into()))??)
    }

    /// Evaluates a script only while `id` is the session's mounted preview.
    ///
    /// # Errors
    /// Closed/replaced mounts, engine failures and timeouts.
    pub async fn evaluate_on_mount(
        &self,
        id: &MountId,
        script: String,
    ) -> Result<String, PreviewError> {
        self.evaluate_on_mount_checked(id, script, None).await
    }

    /// Rechecks host admission after acquiring the page lock, immediately before queueing evaluation.
    /// The caller serializes permission writes until the evaluation reply; pages cannot supply this callback.
    ///
    /// # Errors
    /// Closed/replaced mounts, withdrawn permission or page ownership, engine failures and timeouts.
    pub async fn evaluate_on_mount_checked(
        &self,
        id: &MountId,
        script: String,
        allowed: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    ) -> Result<String, PreviewError> {
        let _activity = self.session_lock(&id.session_id).await;
        if self.page_mount(&id.session_id).as_ref() != Some(id) {
            return Err(EngineError::NotMounted.into());
        }
        if allowed.is_some_and(|allowed| !allowed()) {
            return Err(EngineError::Platform(
                "Not run: browser permission changed or page ownership ended before input."
                    .to_owned(),
            )
            .into());
        }
        self.touch_pool(&id.session_id);
        Ok(self
            .bounded("evaluate", self.engine.evaluate_isolated(id, script))
            .await?)
    }
}
