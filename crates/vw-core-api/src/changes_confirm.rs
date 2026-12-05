//! Holds the exact Revert plans shown in Changes and Files until the corresponding click uses one.
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;

use vw_changes::RevertConfirmation;
use vw_platform::sync::LockRecover;

use crate::changes_view::RevertPrompt;
use crate::error::{CoreError, ErrorCode};

const MAX_CONFIRMATIONS: usize = 16;

#[derive(PartialEq, Eq)]
pub(crate) enum RevertScope {
    Chat {
        session_id: String,
        review_id: String,
    },
    Folder {
        root: PathBuf,
        head: String,
    },
}

struct PendingRevert {
    id: String,
    scope: RevertScope,
    confirmation: RevertConfirmation,
}

#[derive(Default)]
pub(crate) struct PendingReverts {
    pending: Mutex<VecDeque<PendingRevert>>,
}

pub(crate) fn stale_revert() -> CoreError {
    crate::changes_view::core_error(vw_changes::ChangesError::Stale { path: "*".into() })
}

impl PendingReverts {
    pub(crate) fn insert(
        &self,
        scope: RevertScope,
        confirmation: RevertConfirmation,
    ) -> Result<RevertPrompt, CoreError> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes)
            .map_err(|error| CoreError::new(ErrorCode::Internal, error.to_string()))?;
        let confirmation_id = hex::encode(bytes);
        let prompt = RevertPrompt {
            confirmation_id: confirmation_id.clone(),
            delete_paths: confirmation.delete_paths().iter().cloned().collect(),
            kept: confirmation
                .kept()
                .iter()
                .map(|(path, notice)| (path.clone(), notice.clone()))
                .collect(),
        };
        let mut pending = self.pending.lock_or_recover();
        if pending.len() == MAX_CONFIRMATIONS {
            pending.pop_front();
        }
        pending.push_back(PendingRevert {
            id: confirmation_id,
            scope,
            confirmation,
        });
        Ok(prompt)
    }

    pub(crate) fn take(
        &self,
        id: &str,
        scope: &RevertScope,
    ) -> Result<RevertConfirmation, CoreError> {
        let mut pending = self.pending.lock_or_recover();
        let index = pending
            .iter()
            .position(|entry| entry.id == id)
            .ok_or_else(stale_revert)?;
        let entry = pending.remove(index).ok_or_else(stale_revert)?;
        if &entry.scope != scope {
            return Err(stale_revert());
        }
        Ok(entry.confirmation)
    }
}
