//! Per-session bookkeeping of the Changes hub: which tracker is current, the
//! session's generation, and who may write the session's baseline folder.
//!
//! Depends on: `changes` (`Hub`, `Tracker`, `Review`), tokio `watch`, vw-changes `SessionDir`. Called by:
//! `changes` (`ensure`, `restart`, `forget`), `changes_ops` (the baseline before work, restart,
//! enableHistory), `handoff` (a session id hand-off moves the baseline and the comments).
//! Invariants:
//! - A tracker is created atomically (get-or-insert under the slots lock) and opened once under its own lock,
//!   so concurrent callers share one tracker; no caller's tracker silently replaces another's. Before, two
//!   callers could each build a tracker and the last insert won: a read overwrote "unavailable" with "not
//!   git", and a baseline that ended after its deadline overwrote "unavailable" with itself.
//! - Lock order: a tracker's lock, then the slots lock; never the other way round.
//! - Generation: bumped when a session's review is invalidated (its baseline missed the deadline, the
//!   session was deleted, the user starts reviewing again). A result is installed only under the slots lock
//!   and only if the generation it started in is still current; otherwise it is dropped (its watcher stops)
//!   and, when its caller was writing the baseline folder, that folder is removed.
//! - Review id: every review installed (a new folder, a restart, an expiry) gets a new unpredictable id, kept in the
//!   tracker and here. Keep and Revert act only when the id their caller met is still the tracker's.
//! - At most one writer of a session's baseline folder at a time: the holder of the session's `Claim`.
//!   Taking, moving and restarting a baseline need it; reads never write the folder and never load it while
//!   someone else holds the claim. Dropping the claim releases it (also on a panic).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use vw_platform::sync::LockRecover;

use tokio::sync::watch;
use tokio::time::Instant;
use tracing::warn;
use vw_changes::SessionDir;

use crate::changes::{CleanupIssue, Hub, Review, Tracker};

/// The hub's per-session maps, behind one lock.
#[derive(Default)]
pub(crate) struct Slots {
    /// The current tracker of each session.
    trackers: HashMap<String, Arc<Mutex<Tracker>>>,
    /// Each session's generation (absent: 0).
    generations: HashMap<String, u64>,
    /// The last generation handed out (shared by all sessions, so a number is never reused).
    next: u64,
    /// The receiver of each session's claim; the claim is held while its sender lives.
    claims: HashMap<String, watch::Receiver<()>>,
    /// The id of each session's current review (`Tracker::review_id`), readable without the tracker's lock.
    reviews: HashMap<String, String>,
}

impl Slots {
    fn generation(&self, session_id: &str) -> u64 {
        self.generations.get(session_id).copied().unwrap_or(0)
    }

    fn bump(&mut self, session_id: &str) -> u64 {
        self.next += 1;
        self.generations.insert(session_id.to_owned(), self.next);
        self.next
    }

    /// A new review id for `session_id` (`None`, and none kept, when no random id is available: no review is
    /// then offered to Keep or Revert).
    fn mint(&mut self, session_id: &str) -> Option<String> {
        let mut bytes = [0_u8; 16];
        let id = getrandom::fill(&mut bytes)
            .ok()
            .map(|()| format!("review-{}", hex::encode(bytes)));
        match &id {
            Some(id) => self.reviews.insert(session_id.to_owned(), id.clone()),
            None => self.reviews.remove(session_id),
        };
        id
    }

    /// The receiver of a claim that is still held.
    fn held(&self, session_id: &str) -> Option<watch::Receiver<()>> {
        self.claims
            .get(session_id)
            .filter(|rx| rx.has_changed().is_ok())
            .cloned()
    }
}

/// Test hooks around baseline work and background refresh (`CoreConfig::changes_test_hooks`).
/// They run on the work's blocking thread; production cores have none.
pub trait ChangesTestHooks: Send + Sync {
    /// Before a background refresh reads git state, on its blocking thread.
    fn before_refresh(&self, _session_id: &str) {}
    /// Before the baseline is looked up or taken (blocking here makes it end past the deadline).
    fn before_take(&self, _session_id: &str) {}
    /// Inside the take, after the baseline was written and before it is installed (blocking here makes a
    /// baseline that was taken in time end past the deadline). Called for every baseline writer.
    fn before_install(&self, _session_id: &str) {}
    /// After its result was installed or dropped (a dropped baseline's folder is already removed).
    fn after_take(&self, _session_id: &str) {}
    /// In the take, after the folder was listed (its file count is known to the deadline) and before any file is
    /// read (blocking here simulates a slow read of a big folder).
    fn after_listing(&self, _session_id: &str) {}
    /// In the move of a chat to another folder, after the folder was compared with its last commit and before the
    /// starting point is saved (on the blocking thread).
    fn after_probe(&self, _session_id: &str) {}
    /// In that move, after the starting point was saved at the last commit and before it is looked at again.
    fn after_save(&self, _session_id: &str) {}
    /// At the start of a Keep or Revert, on its blocking thread, before it looks at the session's folder or review.
    fn before_act(&self, _session_id: &str) {}
}

/// The right to write one session's baseline folder; released when dropped.
#[must_use = "dropping a claim releases it"]
pub(crate) struct Claim {
    _held: watch::Sender<()>,
    /// The session's generation when the claim was taken: a baseline taken under this claim belongs to it,
    /// so work that starts after the generation ended (the deadline passed before its thread ran) does
    /// nothing on Windows.
    pub(crate) generation: u64,
    /// Set once the baseline is written (or loaded), before the file watcher starts: a deadline that passes
    /// later names the watcher's start, not the recording, as the late part.
    pub(crate) written: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Hub {
    /// Snapshot the trackers without holding the slots lock while a watcher or git reader finishes.
    pub(crate) fn watch_trackers(&self) -> Vec<Arc<Mutex<Tracker>>> {
        self.slots().trackers.values().cloned().collect()
    }

    pub(crate) fn slots(&self) -> MutexGuard<'_, Slots> {
        self.slots.lock_or_recover()
    }

    /// The id of the session's current review, if it has one (never waits for a tracker).
    pub(crate) fn review_id(&self, session_id: &str) -> Option<String> {
        self.slots().reviews.get(session_id).cloned()
    }

    /// Whether `tracker` (the caller holds its lock) is still the session's current one and `review_id` its
    /// current review: the check that a Keep or Revert met the review it acts on.
    pub(crate) fn holds(
        &self,
        session_id: &str,
        tracker: &Arc<Mutex<Tracker>>,
        review_id: Option<&str>,
    ) -> bool {
        let slots = self.slots();
        review_id.is_some()
            && slots.reviews.get(session_id).map(String::as_str) == review_id
            && slots
                .trackers
                .get(session_id)
                .is_some_and(|current| Arc::ptr_eq(current, tracker))
    }

    /// The current tracker of `session_id`, if one exists.
    pub(crate) fn tracker(&self, session_id: &str) -> Option<Arc<Mutex<Tracker>>> {
        self.slots().trackers.get(session_id).cloned()
    }

    /// The current tracker of `session_id` (an unopened one for `folder` when missing) and the session's
    /// generation, read together.
    pub(crate) fn get_or_insert(
        &self,
        session_id: &str,
        folder: &Path,
    ) -> (Arc<Mutex<Tracker>>, u64) {
        let mut slots = self.slots();
        let generation = slots.generation(session_id);
        let tracker = slots
            .trackers
            .entry(session_id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(Tracker::unopened(folder))))
            .clone();
        (tracker, generation)
    }

    /// Runs `apply` (the caller holds `tracker`'s lock) under the slots lock if `generation` is still the
    /// session's, and makes `tracker` the current one. `apply` gets the id of the review it installs: a new one
    /// each time. A reader (`writer: false`) never replaces a different current tracker. Returns whether `apply`
    /// ran; when it did not, everything it captured is dropped.
    pub(crate) fn install(
        &self,
        session_id: &str,
        generation: u64,
        tracker: &Arc<Mutex<Tracker>>,
        writer: bool,
        apply: impl FnOnce(Option<String>),
    ) -> bool {
        let mut slots = self.slots();
        if slots.generation(session_id) != generation {
            return false;
        }
        match slots.trackers.get(session_id) {
            Some(current) if Arc::ptr_eq(current, tracker) => {}
            Some(_) if !writer => return false,
            _ => {
                slots
                    .trackers
                    .insert(session_id.to_owned(), tracker.clone());
            }
        }
        let review = slots.mint(session_id);
        apply(review);
        true
    }

    /// The session's claim if nobody holds it.
    pub(crate) fn claim(&self, session_id: &str) -> Option<Claim> {
        self.claim_or_held(session_id).ok()
    }

    fn claim_or_held(&self, session_id: &str) -> Result<Claim, watch::Receiver<()>> {
        let mut slots = self.slots();
        if let Some(held) = slots.held(session_id) {
            return Err(held);
        }
        let (sender, receiver) = watch::channel(());
        slots.claims.insert(session_id.to_owned(), receiver);
        Ok(Claim {
            _held: sender,
            generation: slots.generation(session_id),
            written: std::sync::Arc::default(),
        })
    }

    /// Whether someone holds the session's claim.
    pub(crate) fn claimed(&self, session_id: &str) -> bool {
        self.slots().held(session_id).is_some()
    }

    /// The session's claim, waiting for its holder to release it; `None` when `until` passes first.
    pub(crate) async fn claim_wait(
        &self,
        session_id: &str,
        until: Option<Instant>,
    ) -> Option<Claim> {
        loop {
            let mut held = match self.claim_or_held(session_id) {
                Ok(claim) => return Some(claim),
                Err(held) => held,
            };
            // Nothing is ever sent: `changed` ends when the holder drops the claim.
            let released = held.changed();
            match until {
                Some(until) => {
                    if tokio::time::timeout_at(until, released).await.is_err() {
                        return None;
                    }
                }
                None => {
                    let _ = released.await;
                }
            }
        }
    }

    /// The baseline of `session_id` missed its deadline: a new generation (so the late result is dropped
    /// when it ends) whose tracker says "unavailable" with `reason`. Returns that generation.
    pub(crate) fn expire(&self, session_id: &str, folder: &Path, reason: &str) -> u64 {
        let mut tracker = Tracker::unopened(folder);
        tracker.review = Some(Review::Unavailable(reason.to_owned()));
        tracker.opened = true;
        let mut slots = self.slots();
        let generation = slots.bump(session_id);
        tracker.review_id = slots.mint(session_id);
        slots
            .trackers
            .insert(session_id.to_owned(), Arc::new(Mutex::new(tracker)));
        generation
    }

    /// A new generation for `session_id` (the user starts reviewing again). Returns it.
    pub(crate) fn renew(&self, session_id: &str) -> u64 {
        self.slots().bump(session_id)
    }

    /// Forgets a session (its watcher stops). With `delete_data` (the session was deleted) its generation
    /// ends too and its baseline folder and comments are removed. Returns whether cleanup was incomplete.
    pub(crate) fn forget(&self, session_id: &str, delete_data: bool) -> bool {
        {
            let mut slots = self.slots();
            slots.trackers.remove(session_id);
            slots.reviews.remove(session_id);
            if delete_data {
                slots.bump(session_id);
            }
        }
        if !delete_data {
            return false;
        }
        let baseline_retained = self.remove_data(session_id);
        if let Some(comments) = &self.comments
            && let Err(error) = comments.remove_session(session_id)
        {
            warn!(session_id, %error, "changes: diff comments not removed");
            return true;
        }
        baseline_retained
    }

    /// Session `old`'s conversation continues as `new` (a hand-off): its tracker stops (the next read of
    /// `new` opens the moved baseline), its generation ends, and its baseline folder and diff comments move to
    /// `new` (blocking). If the folder cannot be transferred intact (including a busy writer), the destination
    /// is marked unknown and its current review/generation invalidated rather than guessing a new baseline.
    /// Returns the comment cleanup issue, if any.
    pub(crate) fn hand_off(&self, old: &str, new: &str) -> Option<CleanupIssue> {
        let busy = {
            let mut slots = self.slots();
            slots.trackers.remove(old);
            slots.reviews.remove(old);
            slots.bump(old);
            slots.held(old).is_some()
        };
        let carried = if busy {
            false
        } else if let Some(dir) = &self.dir {
            match SessionDir::rename_existing(dir, old, new) {
                Ok(carried) => carried,
                Err(error) => {
                    warn!(%error, "changes: baseline folder did not follow the hand-off");
                    false
                }
            }
        } else {
            false
        };
        if !carried {
            // Hold the slots lock across invalidation and publication: a destination writer that started
            // earlier cannot install after this generation, and a new one cannot start before the marker.
            let mut slots = self.slots();
            slots.bump(new);
            let removed = slots.trackers.remove(new);
            slots.reviews.remove(new);
            if let Some(dir) = &self.dir {
                let marked = match SessionDir::open(dir, new) {
                    Ok(session_dir) => match crate::changes::changes_pending::mark(&session_dir) {
                        Ok(_) => true,
                        Err(error) => {
                            warn!(session_id = new, %error, "changes: hand-off unknown marker could not be saved");
                            false
                        }
                    },
                    Err(error) => {
                        warn!(session_id = new, %error, "changes: hand-off data folder not usable");
                        false
                    }
                };
                if !marked {
                    // Even if storage cannot record the marker or invalidate the old state, this process
                    // must not reload it. A later lookup rediscovers its folder as an already-lost review.
                    let mut sentinel = Tracker::unopened(Path::new(""));
                    sentinel.opened = true;
                    sentinel.review = Some(Review::StorageLost(
                        "the starting point could not be saved safely".into(),
                    ));
                    slots
                        .trackers
                        .insert(new.to_owned(), Arc::new(Mutex::new(sentinel)));
                }
            }
            drop(slots);
            drop(removed);
        }
        if let Some(comments) = &self.comments
            && let Err(error) = comments.move_session(old, new)
        {
            warn!(%error, "changes: diff comments were not fully moved in the hand-off");
            return Some(match error {
                vw_changes::LineCommentError::OldFileRetained(_) => CleanupIssue::FilesRetained,
                _ => CleanupIssue::CommentsNotMoved,
            });
        }
        None
    }

    /// Removes the session's baseline folder (blocking). Returns whether removal failed.
    fn remove_data(&self, session_id: &str) -> bool {
        if let Some(dir) = &self.dir
            && let Err(error) = SessionDir::remove_existing(dir, session_id)
        {
            warn!(session_id, %error, "changes: baseline folder not removed");
            return true;
        }
        false
    }

    /// Removes the session's baseline folder if `generation` is still the session's (blocking). Used after
    /// a late baseline ended: whatever it wrote goes, unless the session was reviewed again meanwhile.
    pub(crate) fn remove_data_if(&self, session_id: &str, generation: u64) {
        let current = self.slots().generation(session_id);
        if current == generation
            && let Some(dir) = &self.dir
        {
            crate::changes::changes_pending::remove_if_safe(dir, session_id);
        }
    }
}
