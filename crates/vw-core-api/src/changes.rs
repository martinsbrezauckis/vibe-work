//! The core's side of the Changes tab: one tracker per session (its review
//! baseline, file watcher and turn labels), the baseline taken before a session's work starts, and the task
//! that refreshes on file and effect events and tells subscribers (`changesUpdated`).
//!
//! Depends on: vw-changes (git review), `changes_facts` (session state), `changes_view` (wire types),
//! `core::Shared`, `subscription`, `event`. Called by: `dispatch` (`before_work` hook, the `changes`
//! command through `changes_ops`), `core` (start, drop).
//! Invariants:
//! - Git work runs on `spawn_blocking`, never on the async runtime, holding only that session's tracker.
//! - The baseline exists before Vibe receives the session's first `turn/start`, `turn/retry`, `session/turn/enqueue`,
//!   `session/turn/queue/resume`, `session/shellCommand` or `loops/run` (`before_work` runs inside `forward`, before the
//!   gate call). A baseline that
//!   takes longer than `CoreConfig::changes_baseline_limit` is discarded (taken late, it could contain the agent's first edits)
//!   and the review is reported unavailable.
//! - A failure here never blocks a turn: it is logged and shown in the tab.

#[path = "changes_pending.rs"]
pub(crate) mod changes_pending;
#[path = "changes_refresh.rs"]
mod changes_refresh;
#[path = "changes_transition.rs"]
mod changes_transition;
use changes_refresh::run;
pub(crate) use changes_refresh::{build_view, refresh_and_emit};
use changes_transition::Candidate;
use vw_platform::sync::LockRecover;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::warn;
use vw_changes::{Baseline, Debounce, Diff, SessionDir, TurnLabel, Watcher};

use crate::changes_facts::{Place, path_key, place};
use crate::changes_slots::{ChangesTestHooks, Claim, Slots};
use crate::changes_view::{ChangesMode, ChangesView};
use crate::core::Shared;
use crate::event::CoreEvent;
use crate::subscription::CoreSubscription;

#[path = "changes_baseline.rs"]
mod baseline;
pub(crate) use baseline::{
    BASELINE_CEILING, BASELINE_FREE_FILES, BASELINE_LIMIT, BASELINE_PER_FILE, Listed, scaled_limit,
};

/// Requests that start or authorize work in a session folder: the baseline must exist before Vibe gets them.
/// Run now makes the saved loop due for the next idle tick; queue resume or releasing an edit can schedule a drain.
pub(crate) fn starts_work(method: &str) -> bool {
    matches!(
        method,
        "turn/start"
            | "turn/retry"
            | "session/turn/enqueue"
            | "session/turn/queue/resume"
            | "session/turn/queue/edit/save"
            | "session/turn/queue/edit/cancel"
            | "session/shellCommand"
            | "loops/run"
    )
}

#[cfg(test)]
mod retry_work_tests {
    #[test]
    fn a_retry_gets_the_same_prework_baseline_as_send() {
        assert!(super::starts_work("turn/start"));
        assert!(super::starts_work("turn/retry"));
        assert!(super::starts_work("loops/run"));
        assert!(!super::starts_work("session/read"));
    }
}

/// Changes cleanup that remains after the chat action succeeded.
pub(crate) enum CleanupIssue {
    /// A delete or hand-off left files behind.
    FilesRetained,
    /// The hand-off could not read or save the comments.
    CommentsNotMoved,
}

/// The git review of a tracked session.
pub(crate) enum Review {
    /// A baseline (and a watcher when it could start).
    Git {
        baseline: Box<Baseline>,
        watcher: Option<Watcher>,
    },
    /// A git folder whose review cannot run.
    Unavailable(String),
    /// Storage could not record unknown; stays lost in memory but displays the existing unavailable view.
    StorageLost(String),
    /// The session's baseline was lost or tampered with: changes are shown against `HEAD` (read only) until
    /// the user starts reviewing again (`restart`). Never replaced silently.
    Lost {
        /// Why, for the user.
        reason: String,
        /// The read-only "against the last commit" view (`None` when even that failed).
        against_head: Option<Box<Baseline>>,
    },
}

/// One session's Changes state.
pub(crate) struct Tracker {
    /// The folder the review belongs to.
    pub(crate) folder: PathBuf,
    /// `None`: not a git folder (effects mode).
    pub(crate) review: Option<Review>,
    /// The last refresh's fingerprint (events are sent only when it changes).
    pub(crate) fingerprint: String,
    /// Files first seen changed while a turn ran: path -> (blob then, label).
    pub(crate) observed: HashMap<String, (Option<String>, TurnLabel)>,
    /// The last diff (folder sessions, events).
    pub(crate) last: Option<Diff>,
    /// Whether `review` was looked up (a stored baseline loaded, git asked): an unopened tracker was just
    /// created and is opened by the first `ensure` that holds its lock.
    pub(crate) opened: bool,
    /// The id of the installed review, new whenever the review is replaced (`Hub::install`). Keep and Revert
    /// act only on the review whose id their caller met.
    pub(crate) review_id: Option<String>,
    /// Nearest Git entry at the last discovery, including a parent repository.
    git_entry: Option<PathBuf>,
}

// This is a cheap rediscovery hint; Git itself still decides the repository and scope.
fn nearest_git_entry(folder: &Path) -> Option<PathBuf> {
    folder.ancestors().find_map(|parent| {
        let entry = parent.join(".git");
        entry.symlink_metadata().is_ok().then_some(entry)
    })
}

impl Tracker {
    /// A tracker for `folder` that has not looked for its review yet.
    pub(crate) fn unopened(folder: &Path) -> Self {
        Self {
            folder: folder.to_path_buf(),
            review: None,
            fingerprint: String::new(),
            observed: HashMap::new(),
            last: None,
            opened: false,
            review_id: None,
            git_entry: nearest_git_entry(folder),
        }
    }
}

#[path = "changes_confirm.rs"]
mod confirmation;
pub(crate) use confirmation::{PendingReverts, RevertScope, stale_revert};

/// All trackers plus the refresh task.
pub(crate) struct Hub {
    pub(crate) reverts: PendingReverts,
    pub(crate) dir: Option<PathBuf>,
    /// The diff line comments, in `<dir>/line-comments`; `None` with `dir`.
    pub(crate) comments: Option<Arc<vw_changes::LineCommentStore>>,
    /// Trackers, generations and claims (`changes_slots`).
    pub(crate) slots: Mutex<Slots>,
    /// `CoreConfig::changes_test_hooks` (tests only).
    hooks: Option<Arc<dyn ChangesTestHooks>>,
    signals: mpsc::UnboundedSender<String>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<String>>>,
    task: Mutex<Option<JoinHandle<()>>>,
    stop: Arc<tokio::sync::Notify>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        if let Some(task) = self.task.lock_or_recover().take() {
            task.abort();
        }
    }
}

impl Hub {
    /// The hub `config` asks for (`changes_dir`, `changes_test_hooks`).
    pub(crate) fn from_config(config: &crate::core::CoreConfig) -> Self {
        Self::new(
            config.changes_dir.clone(),
            config.changes_test_hooks.clone(),
        )
    }

    /// A hub keeping its data in `dir` (`None`: the Changes tab is off).
    pub(crate) fn new(dir: Option<PathBuf>, hooks: Option<Arc<dyn ChangesTestHooks>>) -> Self {
        if let Some(dir) = &dir
            && let Err(error) = vw_changes::prepare_root(dir)
        {
            warn!(%error, "changes: data folder not usable; the Changes tab is off");
            return Self::new(None, hooks);
        }
        let (signals, receiver) = mpsc::unbounded_channel();
        let comments = dir
            .as_ref()
            .map(|d| Arc::new(vw_changes::LineCommentStore::new(d.join("line-comments"))));
        Self {
            dir,
            comments,
            slots: Mutex::new(Slots::default()),
            reverts: PendingReverts::default(),
            hooks,
            signals,
            receiver: Mutex::new(Some(receiver)),
            task: Mutex::new(None),
            stop: Arc::default(),
        }
    }

    /// Stops scheduling refreshes and joins the current refresh, including its blocking git work.
    pub(crate) async fn shutdown(&self) {
        let task = self.task.lock_or_recover().take();
        self.stop.notify_one();
        if let Some(task) = task {
            let _ = task.await;
        }
        // Watchers can be reading git's ignored list on their own threads. Drop and join them off the runtime.
        let trackers = self.watch_trackers();
        let _ = tokio::task::spawn_blocking(move || {
            for tracker in trackers {
                let mut guard = tracker.lock_or_recover();
                if let Some(Review::Git { watcher, .. }) = &mut guard.review {
                    drop(watcher.take());
                }
            }
        })
        .await;
    }

    /// Blocking: the tracker of `session_id` for `folder`, created when missing and opened once (a stored
    /// baseline is loaded). With `claim` (the caller may write the session's baseline folder) a missing
    /// baseline is taken. A result whose generation ended meanwhile is dropped; a dropped baseline the caller
    /// wrote takes the session's baseline folder with it (`changes_slots`).
    ///
    /// A folder that differs from the tracker's is a move, and it is acted on only for the session's folder
    /// *now*: `here` reads it again under the tracker's lock, so a caller that read the session before it moved
    /// again aligns with the current folder and never moves the review back. A move gets a review of the files as
    /// they are (`open_moved`), never one assumed to start at `HEAD`.
    pub(crate) fn ensure(
        &self,
        session_id: &str,
        folder: &Path,
        claim: Option<&Claim>,
        here: &dyn Fn() -> Option<Place>,
    ) -> Arc<Mutex<Tracker>> {
        // A reader that lost a race with a newer generation looks again (bounded: generations change only on
        // expiry, deletion and restart).
        for _ in 0..3 {
            let (tracker, generation) = self.get_or_insert(session_id, folder);
            if claim.is_some_and(|c| c.generation != generation) {
                // Claimed in a generation that has ended (the deadline passed before this ran): its work
                // would be late, so it does nothing.
                return tracker;
            }
            let mut guard = tracker.lock_or_recover();
            let now = if guard.opened && guard.folder != folder {
                let Some(now) = here() else {
                    // The session is gone: nothing here is current.
                    drop(guard);
                    return tracker;
                };
                Some(now)
            } else {
                None
            };
            let folder = now.as_ref().map_or(folder, |now| now.folder.as_path());
            let moved = guard.opened && guard.folder != folder;
            let git_entry = nearest_git_entry(folder);
            let initialized = !moved
                && guard.opened
                && git_entry.is_some()
                && guard.git_entry != git_entry
                && !matches!(
                    guard.review,
                    Some(Review::Lost { .. } | Review::StorageLost(_))
                );
            let rediscover = moved || initialized;
            let take = claim.is_some()
                && !matches!(
                    guard.review,
                    Some(Review::Git { .. } | Review::Lost { .. } | Review::StorageLost(_))
                );
            if guard.opened && !rediscover && !take {
                drop(guard);
                return tracker;
            }
            // Only a claim holder writes the baseline folder; a reader that sees a move claims it itself, and
            // never loads a stored baseline while someone else is writing it.
            let own_claim = if claim.is_none() && rediscover {
                self.claim(session_id)
            } else {
                None
            };
            if claim.is_none() && own_claim.is_none() && (rediscover || self.claimed(session_id)) {
                drop(guard);
                return tracker;
            }
            let writer = claim.is_some() || own_claim.is_some();
            let candidate = if rediscover {
                let worked = initialized || now.as_ref().is_some_and(|now| now.worked);
                let prior_lost = matches!(
                    guard.review,
                    Some(Review::Lost { .. } | Review::StorageLost(_))
                );
                self.prepare_move(session_id, folder, claim, worked, prior_lost)
            } else {
                Candidate::opened(self.open_review(
                    session_id,
                    folder,
                    claim.is_some(),
                    false,
                    claim,
                ))
            };
            if writer && let Some(hooks) = &self.hooks {
                hooks.before_install(session_id);
            }
            // Recheck after the take and any hold, before installing under the generation lock.
            let candidate = self.vet_candidate(session_id, folder, candidate, rediscover, here);
            let installed = self.install(session_id, generation, &tracker, writer, |id| {
                let review = self.finish_candidate(session_id, candidate);
                if rediscover {
                    guard.observed.clear();
                    guard.last = None;
                }
                guard.folder = folder.to_path_buf();
                guard.review = review;
                guard.review_id = id;
                guard.opened = true;
                guard.git_entry = git_entry;
            });
            drop(guard);
            if installed {
                return tracker;
            }
            if writer {
                // Taken for a generation that ended (the deadline passed, the session was deleted): it may
                // hold the agent's first edits, so neither it nor its folder survives.
                warn!(
                    session_id,
                    "changes: a baseline that ended too late was discarded"
                );
                if let Some(dir) = &self.dir {
                    changes_pending::remove_if_safe(dir, session_id);
                }
                return self.get_or_insert(session_id, folder).0;
            }
        }
        self.get_or_insert(session_id, folder).0
    }

    /// Blocking: the review for `folder`: `None` without git; a loaded or new baseline; `Unavailable` with
    /// the reason when git refuses.
    fn open_review(
        &self,
        session_id: &str,
        folder: &Path,
        take: bool,
        from_head: bool,
        claim: Option<&Claim>,
    ) -> Option<Review> {
        let Some(dir) = &self.dir else {
            return Some(Review::Unavailable(
                "the app has no data folder for reviews".into(),
            ));
        };
        let repo = match vw_changes::discover(folder) {
            Ok(Some(repo)) => repo,
            Ok(None) => return None,
            Err(error) => return Some(Review::Unavailable(error.to_string())),
        };
        let session_dir = match SessionDir::open(dir, session_id) {
            Ok(d) => d,
            Err(error) => return Some(Review::Unavailable(error.to_string())),
        };
        if !from_head && !matches!(changes_pending::pending(&session_dir), Ok(false)) {
            return Some(lost_review(repo, &session_dir, MOVED_REASON.into()));
        }
        let loaded = if from_head {
            vw_changes::Loaded::None
        } else {
            Baseline::open(repo.clone(), session_dir.clone())
        };
        let baseline = match loaded {
            vw_changes::Loaded::Ready(b) => *b,
            vw_changes::Loaded::Lost(reason) => {
                warn!(session_id, %reason, "changes: the baseline is lost; showing changes against HEAD");
                return Some(lost_review(repo, &session_dir, reason));
            }
            vw_changes::Loaded::None if !take && !from_head => return None,
            vw_changes::Loaded::None => {
                let made = if from_head {
                    Baseline::from_head(repo, session_dir)
                } else {
                    Baseline::take(repo, session_dir)
                };
                match made {
                    Ok(b) => b,
                    Err(error) => {
                        warn!(session_id, %error, "changes: baseline not taken");
                        return Some(Review::Unavailable(error.to_string()));
                    }
                }
            }
        };
        Some(self.start(session_id, baseline, claim))
    }

    /// The review of a baseline that was written (or loaded): its file watcher starts.
    fn start(&self, session_id: &str, baseline: Baseline, claim: Option<&Claim>) -> Review {
        if let Some(claim) = claim {
            claim
                .written
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let watcher = self.start_watcher(session_id, &baseline);
        Review::Git {
            baseline: Box::new(baseline),
            watcher,
        }
    }

    /// Blocking: the review of a session whose folder changed to `folder`, and whether it holds a baseline taken
    /// from the files as they were found. The files in the new folder are not known to be the chat's, so:
    /// - the folder is exactly its last commit (no change, no added or deleted file, no note about files not
    ///   read), checked again after the starting point was saved: `HEAD`, which is the files as they are;
    /// - otherwise, before the agent worked: the baseline is the files as they are (what is there is the
    ///   person's, never the chat's change);
    /// - otherwise (the agent may already have edited): the starting point is unknown, shown like a lost one,
    ///   read only, until the person starts reviewing from now (`restart`).
    ///
    /// Never an unproven `HEAD`: a doubt, a failure or a slow repository ends in the second or third case, or
    /// in "unavailable", never in `HEAD`.
    fn open_moved(
        &self,
        session_id: &str,
        folder: &Path,
        claim: Option<&Claim>,
        worked: bool,
    ) -> (Option<Review>, bool) {
        let Some(dir) = &self.dir else {
            return (
                Some(Review::Unavailable(
                    "the app has no data folder for reviews".into(),
                )),
                false,
            );
        };
        let unavailable = |error: String| (Some(Review::Unavailable(error)), false);
        let repo = match vw_changes::discover(folder) {
            Ok(Some(repo)) => repo,
            Ok(None) => return (None, false),
            Err(error) => return unavailable(error.to_string()),
        };
        let session_dir = match SessionDir::open(dir, session_id) {
            Ok(d) => d,
            Err(error) => return unavailable(error.to_string()),
        };
        // A display diff deliberately applies Git's line-ending rules. Compare a separately scanned raw
        // tree too; an empty displayed diff alone cannot prove that the person's bytes equal HEAD.
        let nothing_changed = |baseline: &Baseline| -> Result<bool, vw_changes::ChangesError> {
            let diff = vw_changes::refresh(baseline)?;
            if !diff.files.is_empty() || !diff.notes.is_empty() {
                return Ok(false);
            }
            let bytes = Baseline::take(repo.clone(), session_dir.child("byte-probe")?)?;
            let equal = !bytes.repo().tracked_only
                && bytes.large().is_empty()
                && bytes.state().tree == baseline.state().tree;
            drop(bytes);
            let _ = std::fs::remove_dir_all(session_dir.path().join("byte-probe"));
            Ok(equal)
        };
        let asked = match vw_changes::against_head(repo.clone(), &session_dir) {
            Ok(asked) => asked,
            Err(error) => return unavailable(error.to_string()),
        };
        let clean = match nothing_changed(&asked) {
            Ok(clean) => clean,
            Err(error) => return unavailable(error.to_string()),
        };
        if let Some(hooks) = &self.hooks {
            hooks.after_probe(session_id);
        }
        if !clean && worked {
            return (Some(moved_unknown(Box::new(asked))), false);
        }
        let _ = std::fs::remove_dir_all(session_dir.path().join("against-head"));
        let made = if clean {
            Baseline::from_head(repo.clone(), session_dir.clone())
        } else {
            Baseline::take(repo.clone(), session_dir.clone())
        };
        let baseline = match made {
            Ok(baseline) => baseline,
            Err(error) => {
                warn!(session_id, %error, "changes: baseline not taken");
                return unavailable(error.to_string());
            }
        };
        if clean {
            // Saved at HEAD: whatever appeared since the check (the person's or the agent's) is not a start.
            if let Some(hooks) = &self.hooks {
                hooks.after_save(session_id);
            }
            if !matches!(nothing_changed(&baseline), Ok(true)) {
                drop(baseline);
                if worked {
                    return (self.unknown(session_id, folder), false);
                }
                let taken = Baseline::take(repo, session_dir);
                return match taken {
                    Ok(baseline) => (Some(self.start(session_id, baseline, claim)), true),
                    Err(error) => unavailable(error.to_string()),
                };
            }
        }
        (Some(self.start(session_id, baseline, claim)), !clean)
    }

    /// Blocking: the read-only unknown starting point of a moved chat, shown against the last commit. Whatever
    /// persistent marker prevents a restart from loading a baseline taken from files that may hold the
    /// agent's edits.
    fn unknown(&self, session_id: &str, folder: &Path) -> Option<Review> {
        let dir = self.dir.as_ref()?;
        let repo = match vw_changes::discover(folder) {
            Ok(Some(repo)) => repo,
            Ok(None) => return None,
            Err(error) => return Some(Review::Unavailable(error.to_string())),
        };
        let session_dir = match SessionDir::open(dir, session_id) {
            Ok(d) => d,
            Err(error) => return Some(Review::Unavailable(error.to_string())),
        };
        Some(match vw_changes::against_head(repo, &session_dir) {
            Ok(probe) => moved_unknown(Box::new(probe)),
            Err(error) => Review::Unavailable(error.to_string()),
        })
    }

    /// Blocking: replaces a baseline of the files as found (taken while the agent may have begun to work, so it
    /// may hold its first edits) with the read-only unknown starting point.
    fn not_trusted(
        &self,
        session_id: &str,
        folder: &Path,
        review: Option<Review>,
    ) -> Option<Review> {
        // Its watcher stops; the pending marker keeps its data from becoming writable after a restart.
        drop(review);
        self.unknown(session_id, folder)
    }

    /// Blocking: takes a new baseline for `session_id` now (the user's explicit "start reviewing from now"),
    /// in a new generation: anything still in flight for the old one is dropped when it ends. `_claim`: the
    /// caller holds the session's claim (it waited for any baseline still being taken).
    pub(crate) fn restart(
        &self,
        session_id: &str,
        folder: &Path,
        _claim: &Claim,
        here: &dyn Fn() -> Option<Place>,
    ) -> Arc<Mutex<Tracker>> {
        self.renew(session_id);
        let (tracker, generation) = self.get_or_insert(session_id, folder);
        let mut guard = tracker.lock_or_recover();
        let fresh = self.dir.as_ref().and_then(|dir| {
            let repo = vw_changes::discover(folder).ok().flatten()?;
            let session_dir = match SessionDir::open(dir, session_id) {
                Ok(session_dir) => session_dir,
                Err(error) => return Some(Review::StorageLost(error.to_string())),
            };
            if let Err(error) = changes_pending::mark(&session_dir) {
                return Some(Review::StorageLost(error.to_string()));
            }
            Some(match Baseline::take(repo, session_dir) {
                Ok(baseline) => {
                    let watcher = self.start_watcher(session_id, &baseline);
                    Review::Git {
                        baseline: Box::new(baseline),
                        watcher,
                    }
                }
                Err(error) => Review::Unavailable(error.to_string()),
            })
        });
        let Some(review) = fresh else {
            // Not a git folder (or no data folder): nothing to restart; the normal lookup.
            drop(guard);
            return self.ensure(session_id, folder, None, here);
        };
        let installed = self.install(session_id, generation, &tracker, true, |id| {
            let current = here().is_some_and(|place| path_key(&place.folder) == path_key(folder));
            let review = if matches!(review, Review::Git { .. }) && current {
                let cleared = self
                    .dir
                    .as_ref()
                    .and_then(|dir| SessionDir::open(dir, session_id).ok())
                    .is_some_and(|dir| changes_pending::clear(&dir).is_ok());
                if cleared {
                    review
                } else {
                    Review::StorageLost("the starting point could not be saved safely".into())
                }
            } else if !current {
                Review::StorageLost("the chat moved while the review was starting".into())
            } else {
                review
            };
            guard.review = Some(review);
            guard.review_id = id;
            guard.folder = folder.to_path_buf();
            guard.opened = true;
            guard.git_entry = nearest_git_entry(folder);
            guard.observed.clear();
            guard.last = None;
        });
        drop(guard);
        if !installed {
            // A late result must not erase the marker that protects its unfinished baseline.
            if let Some(dir) = &self.dir {
                changes_pending::remove_if_safe(dir, session_id);
            }
        }
        tracker
    }

    /// Asks the refresh loop to read `session_id` again now (after a hand-off moved a baseline to it).
    pub(crate) fn request_refresh(&self, session_id: &str) {
        let _ = self.signals.send(session_id.to_owned());
    }

    fn start_watcher(&self, session_id: &str, baseline: &Baseline) -> Option<Watcher> {
        let repo = baseline.repo().clone();
        let session_dir = baseline.dir().clone();
        let signals = self.signals.clone();
        let id = session_id.to_owned();
        let for_ignored = repo.clone();
        // Paths the watcher may drop must be ignored by the baseline's rules too: an ignore rule the agent
        // adds never silences the live refresh (review integrity).
        let watcher = vw_changes::watch(
            repo.root.clone(),
            repo.git_dir.clone(),
            Debounce::default(),
            move || vw_changes::watch_ignored(&for_ignored, &session_dir).unwrap_or_default(),
            move || {
                let _ = signals.send(id.clone());
            },
        );
        match watcher {
            Ok(w) => Some(w),
            Err(error) => {
                warn!(session_id, %error, "changes: no file watcher; refreshes come from Vibe's events");
                None
            }
        }
    }

    /// Starts the refresh task (once).
    pub(crate) fn spawn(&self, shared: &Arc<Shared>) {
        let Some(receiver) = self.receiver.lock_or_recover().take() else {
            return;
        };
        if self.dir.is_none() {
            return;
        }
        let subscription = CoreSubscription::new(shared, None);
        let task = tokio::spawn(run(
            Arc::downgrade(shared),
            subscription,
            receiver,
            self.stop.clone(),
        ));
        *self.task.lock_or_recover() = Some(task);
    }
}

/// Why a moved chat's starting point is not known, as the banner says it (`LostBanner`): the folder it works in
/// already had changes that nothing can attribute to the chat.
const MOVED_REASON: &str = "this folder already had changes that may not be this chat's";

/// The review of a moved chat whose new folder holds edits nobody can attribute: read only, against the last
/// commit, until the person starts reviewing from now.
fn moved_unknown(against_head: Box<Baseline>) -> Review {
    Review::Lost {
        reason: MOVED_REASON.into(),
        against_head: Some(against_head),
    }
}

/// The read-only "against the last commit" review of a session whose baseline was lost.
fn lost_review(repo: vw_changes::Repo, session_dir: &SessionDir, reason: String) -> Review {
    let against_head = match vw_changes::against_head(repo, session_dir) {
        Ok(view) => Some(Box::new(view)),
        Err(error) => {
            warn!(%error, "changes: no view against HEAD either");
            None
        }
    };
    Review::Lost {
        reason,
        against_head,
    }
}

#[cfg(test)]
#[path = "changes_shutdown_tests.rs"]
mod shutdown_tests;

#[cfg(test)]
#[path = "changes_deadline_tests.rs"]
mod deadline_tests;

#[cfg(test)]
#[path = "changes_scaled_limit_tests.rs"]
mod scaled_limit_tests;

impl Shared {
    /// Where the session is now and whether its agent may have worked (`Hub::ensure`'s second look).
    pub(crate) fn place_of(&self, session_id: &str) -> Option<Place> {
        place(&self.store.view(session_id)?.state)
    }
}

/// Sends `changesUpdated` for `view` when `changed`. Every refresh reports its own change, whoever asked
/// for it (a client's read must not swallow the event other clients wait for).
pub(crate) fn emit_if_changed(shared: &Shared, changed: bool, view: &ChangesView) {
    if !changed {
        return;
    }
    shared.emit(CoreEvent::ChangesUpdated {
        session_id: view.session_id.clone(),
        mode: view.mode,
        files: u32::try_from(if view.mode == ChangesMode::Effects {
            view.turns.iter().map(|t| t.files.len()).sum::<usize>()
        } else {
            view.files.len()
        })
        .unwrap_or(u32::MAX),
        fingerprint: view.fingerprint.clone(),
    });
}

#[cfg(test)]
#[path = "changes_attribution_tests.rs"]
mod attribution_tests;

#[cfg(test)]
#[path = "changes_round2_tests.rs"]
mod round2_tests;

#[cfg(test)]
#[path = "changes_move_rig_tests.rs"]
mod move_rig;

#[cfg(test)]
#[path = "changes_move_tests.rs"]
mod move_tests;

#[cfg(test)]
#[path = "changes_move_cases_tests.rs"]
mod move_cases_tests;
