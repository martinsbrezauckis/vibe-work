//! Tracks each request to refresh a chat's instructions until that request is applied.
//! Depends on Refresh's mutex; called by instruction Apply and the next-work barrier.
//! A held token keeps an older refresh from clearing a newer request after an awaited RPC.

use std::sync::Arc;

use super::Refresh;

impl Refresh {
    pub(crate) fn request_instructions(&self, id: &str) {
        self.inner()
            .instructions
            .insert(id.to_owned(), Arc::new(()));
    }

    pub(crate) fn instruction_token(&self, id: &str) -> Option<Arc<()>> {
        self.inner().instructions.get(id).cloned()
    }

    pub(crate) fn instructions_pending(&self, id: &str) -> bool {
        self.inner().instructions.contains_key(id)
    }

    pub(crate) fn instructions_applied(&self, id: &str, expected: &Arc<()>) {
        let mut inner = self.inner();
        if inner
            .instructions
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, expected))
        {
            inner.instructions.remove(id);
        }
    }
}
