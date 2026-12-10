//! The Changes tab's core: what an agent session changed in its folder, and the
//! user's keep or revert per hunk, per file or for everything.
//!
//! Git folders: a per-session **baseline** tree built through a temporary index in our app data
//! ([`Baseline`]), the working tree diffed against it ([`refresh`]), [`keep`] (the baseline moves) and
//! [`revert`] (the working tree moves back), a debounced file [`watch`]er. Git never reads or writes the
//! working tree here: we read files, store their bytes as Git blobs, diff lines in Rust and
//! write reverted files ourselves, so a repository's filters, diff drivers and hooks never run. A refresh still
//! counts a file unchanged when only the line endings git converts on checkout differ (`eol`: git's own rule,
//! repeated in Rust). Folders without git: whether the
//! folder looks like code ([`looks_like_code`]) and the user-confirmed `git init` + first commit
//! ([`init_repository`]).
//!
//! Depends on: the `git` CLI (2.26+), vw-platform (user-only data folder), notify, serde. Knows nothing about
//! Vibe's protocol. Called by: vw-core-api (`changes` command, turn hooks, live refresh).
//! Invariants:
//! - Never writes the user's index, HEAD, branches, refs, stash or config; the only repository writes are
//!   Git objects (and, for `init_repository`, what the user confirmed).
//! - Never runs a program the repository names (filters, textconv, external diff, fsmonitor, hooks, pager):
//!   tested with a hostile repository.
//! - Every action checks that its target is what the user saw; otherwise nothing is written (`Stale`).

mod baseline;
mod diff;
mod eol;
mod error;
mod files;
pub mod git;
mod hold_recovery;
mod hooks;
mod ignored_start;
mod ignoresnap;
mod line_anchor;
mod line_comments;
mod linediff;
mod model;
mod objects;
mod origin;
mod parse;
mod paths;
mod plain;
mod read_fixed;
mod record_progress;
mod repo;
mod review;
mod statcache;
mod store;
mod watch;
mod worktree;

#[cfg(all(test, target_os = "linux"))]
mod git_fifo_timeout_tests;
#[cfg(all(test, unix))]
mod git_unix_controls_tests;
#[cfg(test)]
mod hold_recovery_tests;
#[cfg(test)]
mod not_run;
#[cfg(test)]
mod revert_temp_proof_tests;
#[cfg(test)]
mod test_logs;
#[cfg(all(test, unix))]
mod variable_race_tests;
#[cfg(test)]
mod walkhash_tests;

pub use baseline::{Baseline, FULL_PASS, Loaded, against_head, diff_against_head};
pub use diff::{MAX_CHANGED_LINES, MAX_COMPARE_BYTES, MAX_DIFF_BYTES, refresh};
pub use error::ChangesError;
pub use git::version as git_version;
pub use line_anchor::{AnchorError, LineAnchor, Located, MAX_LINES, anchor_for, line_hash, locate};
pub use line_comments::{
    LineComment, LineCommentError, LineCommentStore, MAX_PER_SESSION, MAX_TEXT, session_key,
};
pub use model::{
    ContentKind, Diff, DiffLine, FileChange, FileStatus, Hunk, LineKind, Target, TurnLabel,
    TurnSource,
};
pub use parse::{RawEntry, fnv_hex};
pub use paths::{display, has_symlinked_parent, inside, inside_bytes, quote, unquote};
pub use plain::{
    FALLBACK_EMAIL, FALLBACK_NAME, InitPlan, MANIFESTS, SOURCE_EXTENSIONS, dismiss_offer,
    init_repository, init_repository_with_identity, looks_like_code, offer_dismissed, plan_init,
};
pub use record_progress::{RecordProgress, with_record_progress};
pub use repo::{MIN_GIT, Repo, discover, head_tree};
pub use review::{
    RevertConfirmation, UserSaveUndo, keep, prepare_revert, record_user_save, repository_relative,
    revert, revert_confirmed, undo_user_save,
};
pub use store::{
    BaselineState, CheckoutIdentity, STATE_VERSION, SessionDir, now_ms, prepare_root,
    valid_session_id,
};
pub use watch::{Debounce, Watcher, watch};
pub use worktree::{LARGE_UNTRACKED, LargeFile, MAX_UNTRACKED, ignored, watch_ignored};

/// One-line statement of what this crate is responsible for, exposed so tests and diagnostics can assert
/// which crate they are looking at.
pub const CRATE_ROLE: &str = "changes review: git baseline, diff by hunk, keep and revert";

/// Returns the crate version from Cargo metadata (the workspace version).
#[must_use]
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
