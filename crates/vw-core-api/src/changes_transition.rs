//! Prepare and verify a folder transition while the caller holds the session tracker.
//! The unknown marker precedes discovery and is cleared only while installing a trusted review.

use std::path::Path;

use vw_changes::SessionDir;

use super::{Hub, Review, changes_pending};
use crate::changes_facts::{Place, path_key};
use crate::changes_slots::Claim;

pub(super) struct Candidate {
    pub(super) review: Option<Review>,
    took: bool,
    marked_new: bool,
    storage_failed: bool,
}

impl Candidate {
    pub(super) fn opened(review: Option<Review>) -> Self {
        Self {
            review,
            took: false,
            marked_new: false,
            storage_failed: false,
        }
    }
}

impl Hub {
    pub(super) fn prepare_move(
        &self,
        session_id: &str,
        folder: &Path,
        claim: Option<&Claim>,
        worked: bool,
        prior_lost: bool,
    ) -> Candidate {
        // Mark before probing or writing: even a crash during discovery cannot resurrect the old baseline.
        let marker = self
            .dir
            .as_ref()
            .ok_or_else(|| "the app has no data folder for reviews".to_owned())
            .and_then(|dir| SessionDir::open(dir, session_id).map_err(|e| e.to_string()))
            .and_then(|dir| changes_pending::mark(&dir).map_err(|e| e.to_string()));
        match marker {
            Err(error) => Candidate {
                review: if self.dir.is_some() {
                    Some(Review::StorageLost(error))
                } else {
                    Some(Review::Unavailable(error))
                },
                storage_failed: true,
                ..Candidate::opened(None)
            },
            Ok(true) => Candidate::opened(self.unknown(session_id, folder)),
            Ok(false) if prior_lost => Candidate::opened(self.unknown(session_id, folder)),
            Ok(false) => {
                let (review, took) = self.open_moved(session_id, folder, claim, worked);
                Candidate {
                    review,
                    took,
                    marked_new: true,
                    storage_failed: false,
                }
            }
        }
    }

    pub(super) fn vet_candidate(
        &self,
        session_id: &str,
        folder: &Path,
        mut candidate: Candidate,
        rediscover: bool,
        here: &dyn Fn() -> Option<Place>,
    ) -> Candidate {
        // A baseline taken after work began, or after the session moved again, is not trusted.
        let latest = (rediscover || candidate.took).then(here).flatten();
        let still_here = latest
            .as_ref()
            .is_some_and(|now| path_key(&now.folder) == path_key(folder));
        if !candidate.storage_failed
            && ((rediscover && !still_here)
                || (candidate.took && latest.as_ref().is_some_and(|now| now.worked)))
        {
            candidate.review = self.not_trusted(session_id, folder, candidate.review);
        }
        candidate
    }

    /// Called inside the generation-checked install, so a late writer cannot clear the marker.
    pub(super) fn finish_candidate(
        &self,
        session_id: &str,
        candidate: Candidate,
    ) -> Option<Review> {
        if candidate.marked_new && matches!(candidate.review, Some(Review::Git { .. })) {
            let cleared = self
                .dir
                .as_ref()
                .and_then(|dir| SessionDir::open(dir, session_id).ok())
                .is_some_and(|dir| changes_pending::clear(&dir).is_ok());
            if !cleared {
                return Some(Review::StorageLost(
                    "the starting point could not be saved safely".into(),
                ));
            }
        }
        candidate.review
    }
}
